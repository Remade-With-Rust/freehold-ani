//! Bitmaps: images in the document, kept as PNG data (what is saved) and decoded once, on first
//! use, into straight-alpha RGBA8 pixels for rendering. Shapes show them through
//! [`crate::Paint::Bitmap`]; an imported image is a rectangle filled with its bitmap.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::sync::{Arc, OnceLock};

/// Unique id of a bitmap in the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BitmapId(pub u64);

/// Largest bitmap edge accepted (pixels).
pub const MAX_BITMAP_EDGE: u32 = 8192;

/// Decoded pixels: `width × height` straight-alpha RGBA8, row by row.
#[derive(Debug, PartialEq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Pixels {
    /// The pixel at `(x, y)`, clamped to the edges, as straight RGBA in `0..=1`.
    pub fn at(&self, x: i64, y: i64) -> [f32; 4] {
        let (w, h) = (i64::from(self.width.max(1)), i64::from(self.height.max(1)));
        let (x, y) = (x.clamp(0, w - 1), y.clamp(0, h - 1));
        let i = ((y * w + x) * 4) as usize;
        match self.rgba.get(i..i + 4) {
            Some(p) => [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0, p[3] as f32 / 255.0],
            None => [0.0; 4],
        }
    }
}

/// A bitmap in the document.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bitmap {
    pub id: BitmapId,
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// The image as PNG.
    #[serde(with = "base64_bytes")]
    pub png: Arc<Vec<u8>>,
    /// Allow Smoothing (ADR 0050): scaled or turned, the image is filtered between its pixels;
    /// off, each pixel stays a hard-edged square (pixel art). On unless a file says otherwise.
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub smoothing: bool,
    #[serde(skip)]
    decoded: Arc<OnceLock<Option<Arc<Pixels>>>>,
}

fn yes() -> bool {
    true
}

fn is_yes(b: &bool) -> bool {
    *b
}

impl PartialEq for Bitmap {
    fn eq(&self, o: &Bitmap) -> bool {
        self.id == o.id && self.name == o.name && self.width == o.width && self.height == o.height && self.smoothing == o.smoothing && (Arc::ptr_eq(&self.png, &o.png) || self.png == o.png)
    }
}

impl Bitmap {
    /// A bitmap from PNG data. `None` when it isn't a readable PNG or is too large.
    pub fn from_png(id: BitmapId, name: impl Into<String>, png: Vec<u8>) -> Option<Bitmap> {
        let px = decode_png(&png)?;
        let (width, height) = (px.width, px.height);
        let decoded = OnceLock::new();
        let _ = decoded.set(Some(Arc::new(px)));
        Some(Bitmap { id, name: name.into(), width, height, png: Arc::new(png), smoothing: true, decoded: Arc::new(decoded) })
    }

    /// A bitmap from PNG or JPEG data (told apart by their signatures; JPEGs become PNG).
    pub fn from_image(id: BitmapId, name: impl Into<String>, data: Vec<u8>) -> Result<Bitmap, ImageError> {
        let png = image_to_png(data)?;
        Bitmap::from_png(id, name, png).ok_or(ImageError::Unreadable)
    }

    /// The decoded pixels (decoded once and shared by every clone). `None` for unreadable data.
    pub fn pixels(&self) -> Option<Arc<Pixels>> {
        self.decoded.get_or_init(|| decode_png(&self.png).map(Arc::new)).clone()
    }
}

/// Decodes PNG data to straight RGBA8, whatever its colour type and bit depth.
pub fn decode_png(data: &[u8]) -> Option<Pixels> {
    let mut dec = rusty_png::Decoder::new(std::io::Cursor::new(data));
    dec.set_transformations(rusty_png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().ok()?;
    let (w, h) = reader.info().size();
    if w == 0 || h == 0 || w > MAX_BITMAP_EDGE || h > MAX_BITMAP_EDGE {
        return None;
    }
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let n = (w * h) as usize;
    let rgba: Vec<u8> = match info.color_type {
        rusty_png::ColorType::Rgba => buf.get(..n * 4)?.to_vec(),
        rusty_png::ColorType::Rgb => buf.get(..n * 3)?.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        rusty_png::ColorType::GrayscaleAlpha => buf.get(..n * 2)?.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        rusty_png::ColorType::Grayscale => buf.get(..n)?.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        rusty_png::ColorType::Indexed => return None, // expanded by normalize_to_color8
    };
    Some(Pixels { width: w, height: h, rgba })
}

/// Why image data can't become a bitmap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageError {
    /// Neither PNG nor JPEG.
    UnknownFormat,
    /// A PNG or JPEG that doesn't decode.
    Unreadable,
    /// Empty, or wider or taller than [`MAX_BITMAP_EDGE`].
    BadSize,
}

impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ImageError::UnknownFormat => "not a PNG or JPEG image",
            ImageError::Unreadable => "a damaged or unsupported image",
            ImageError::BadSize => "the image is empty or larger than 8192 px a side",
        })
    }
}

impl std::error::Error for ImageError {}

/// PNG or JPEG data as PNG: PNG passes through; JPEG is decoded and re-encoded losslessly.
pub fn image_to_png(data: Vec<u8>) -> Result<Vec<u8>, ImageError> {
    if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Ok(data);
    }
    if !data.starts_with(&[0xff, 0xd8, 0xff]) {
        return Err(ImageError::UnknownFormat);
    }
    let (rgba, w, h) = match jpeg_rgba(&data) {
        Ok(d) => d,
        Err(ImageError::BadSize) => return Err(ImageError::BadSize),
        // What rusty_jpeg 0.4.14 refuses even when recovering (a file cut right after a scan
        // header, some flipped markers), or recovers to one flat colour, goes to zune-jpeg, as every
        // JPEG rusty_jpeg 0.4.7 refused did, so such a file opens, or fails, as it did before
        // (house-crate migration gate: 170 damaged files only zune-jpeg opened).
        Err(_) => zune_rgba(&data)?,
    };
    if w == 0 || h == 0 || w > MAX_BITMAP_EDGE || h > MAX_BITMAP_EDGE || rgba.len() != w as usize * h as usize * 4 {
        return Err(ImageError::BadSize);
    }
    encode_png(w, h, &rgba).ok_or(ImageError::Unreadable)
}

/// A JPEG decoded by `rusty_jpeg` (Remade With Rust) to straight RGBA8: grey spread to RGB, CMYK
/// converted without a profile, samples wider than 8 bits (12-bit, lossless up to 16) scaled to 8.
///
/// Damaged data is recovered, not refused: rusty_jpeg does so by default since 0.4.9, as
/// libjpeg-turbo does (a file cut short opens with its missing part grey; other damage is repaired
/// as far as it goes, the repairs listed in `warnings()`). Ani recovered damaged files before too,
/// through zune-jpeg, to which every JPEG rusty_jpeg 0.4.7 refused went (and which upstream decodes
/// every JPEG with); the repaired pixels can differ from zune's. A repaired picture of one flat
/// colour (nothing of the image recovered) is refused here, so the caller's zune-jpeg fallback
/// decides it, as before.
fn jpeg_rgba(data: &[u8]) -> Result<(Vec<u8>, u32, u32), ImageError> {
    use rusty_jpeg::decode::{Decoder, PixelFormat};
    let mut dec = Decoder::new(data);
    dec.read_info().map_err(|_| ImageError::Unreadable)?;
    let frame = dec.frame_header().ok_or(ImageError::Unreadable)?;
    // `None` for a two-component lossless frame (a DNG tile), which is no picture.
    let info = dec.info().ok_or(ImageError::Unreadable)?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    // Refused before the pixels are decoded, not after.
    if w == 0 || h == 0 || w > MAX_BITMAP_EDGE || h > MAX_BITMAP_EDGE {
        return Err(ImageError::BadSize);
    }
    let px: Vec<u8> = if frame.precision == 8 {
        dec.decode().map_err(|_| ImageError::Unreadable)?
    } else {
        // Unscaled, in 0..2^precision. 16 bits keep the top byte, as Ani read 16-bit lossless grey
        // before; other widths are scaled to the full 8-bit range (rusty_jpeg 0.4.7 refused 12-bit
        // DCT and colour lossless, and its narrower grey came out dark).
        let max = (1u32 << frame.precision.clamp(1, 16)) - 1;
        let wide = dec.decode_u16().map_err(|_| ImageError::Unreadable)?;
        if frame.precision == 16 {
            wide.iter().map(|&v| (v >> 8) as u8).collect()
        } else {
            wide.iter().map(|&v| ((u32::from(v).min(max) * 255 + max / 2) / max) as u8).collect()
        }
    };
    let n = w as usize * h as usize;
    let rgba: Vec<u8> = match info.pixel_format {
        PixelFormat::L8 | PixelFormat::L16 => px.get(..n).ok_or(ImageError::BadSize)?.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        PixelFormat::RGB24 => px.get(..n * 3).ok_or(ImageError::BadSize)?.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect(),
        PixelFormat::CMYK32 => px
            .get(..n * 4)
            .ok_or(ImageError::BadSize)?
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[c, m, y, k]| {
                let k = 255 - u32::from(k);
                let f = |ink: u8| ((255 - u32::from(ink)) * k / 255) as u8;
                [f(c), f(m), f(y), 255]
            })
            .collect(),
    };
    if !dec.warnings().is_empty() && rgba.chunks_exact(4).all(|p| p == &rgba[..4]) {
        return Err(ImageError::Unreadable);
    }
    Ok((rgba, w, h))
}

/// A JPEG rusty_jpeg 0.4.14 refuses even in its recovering mode, through zune-jpeg, as upstream
/// AniCraft decodes every JPEG (to RGBA, so such a file reads exactly as it did). Except four-ink JPEGs (CMYK, YCCK): zune-jpeg 0.5's
/// CMYK-to-RGBA path writes packed RGB triples into the RGBA rows, which garbles every one (upstream
/// AniCraft imports them that way), so those are asked for RGB, which zune converts correctly, and
/// given an opaque alpha here.
fn zune_rgba(data: &[u8]) -> Result<(Vec<u8>, u32, u32), ImageError> {
    use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    let opts = |out| DecoderOptions::default().jpeg_set_out_colorspace(out);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), opts(ColorSpace::RGBA));
    let four_inks = dec.decode_headers().is_ok() && matches!(dec.input_colorspace(), Some(ColorSpace::CMYK | ColorSpace::YCCK));
    let rgba = if four_inks {
        dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), opts(ColorSpace::RGB));
        let rgb = dec.decode().map_err(|_| ImageError::Unreadable)?;
        rgb.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect()
    } else {
        dec.decode().map_err(|_| ImageError::Unreadable)?
    };
    let (w, h) = dec.dimensions().ok_or(ImageError::Unreadable)?;
    Ok((rgba, u32::try_from(w).map_err(|_| ImageError::BadSize)?, u32::try_from(h).map_err(|_| ImageError::BadSize)?))
}

/// Straight RGBA8 pixels as PNG.
fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = rusty_png::Encoder::new(&mut out, w, h);
        enc.set_color(rusty_png::ColorType::Rgba);
        enc.set_depth(rusty_png::BitDepth::Eight);
        let mut wr = enc.write_header().ok()?;
        wr.write_image_data(rgba).ok()?;
    }
    Some(out)
}

/// Bytes as base64 text in files.
pub(crate) mod base64_bytes {
    use super::*;

    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn encode(data: &[u8]) -> String {
        let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
        for chunk in data.chunks(3) {
            let b = [chunk.first().copied().unwrap_or(0), chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
                if i <= chunk.len() {
                    out.push(ALPHABET[((n >> shift) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    pub fn decode(text: &str) -> Option<Vec<u8>> {
        let val = |c: u8| ALPHABET.iter().position(|&a| a == c).map(|v| v as u32);
        let clean: Vec<u8> = text.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
        if !clean.len().is_multiple_of(4) {
            return None;
        }
        let mut out = Vec::with_capacity(clean.len() / 4 * 3);
        for q in clean.chunks(4) {
            let pad = q.iter().rev().take_while(|&&c| c == b'=').count();
            if pad > 2 {
                return None;
            }
            let mut n = 0u32;
            for (i, &c) in q.iter().enumerate() {
                n <<= 6;
                if i < 4 - pad {
                    n |= val(c)?;
                }
            }
            let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
            out.extend_from_slice(bytes.get(..3 - pad)?);
        }
        Some(out)
    }

    pub fn serialize<S: Serializer>(data: &Arc<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&encode(data))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<Vec<u8>>, D::Error> {
        let text = String::deserialize(d)?;
        decode(&text).map(Arc::new).ok_or_else(|| serde::de::Error::custom("bitmap data is not valid base64"))
    }
}

pub use base64_bytes::decode as base64_decode;
pub use base64_bytes::encode as base64_encode;

#[cfg(test)]
mod tests {
    use super::*;

    fn png_of(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = rusty_png::Encoder::new(&mut out, w, h);
            enc.set_color(rusty_png::ColorType::Rgba);
            enc.set_depth(rusty_png::BitDepth::Eight);
            let mut wr = enc.write_header().unwrap();
            wr.write_image_data(rgba).unwrap();
        }
        out
    }

    #[test]
    fn base64_round_trips() {
        for data in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar", &[0, 255, 128, 7, 9]] {
            let e = base64_bytes::encode(data);
            assert_eq!(base64_bytes::decode(&e).as_deref(), Some(data), "{e}");
        }
        assert_eq!(base64_bytes::encode(b"foobar"), "Zm9vYmFy");
        assert!(base64_bytes::decode("abc").is_none());
        assert!(base64_bytes::decode("ab$=").is_none());
    }

    #[test]
    fn bitmaps_decode_once_and_survive_a_save() {
        let px = [255, 0, 0, 255, 0, 255, 0, 128];
        let b = Bitmap::from_png(BitmapId(3), "two", png_of(2, 1, &px)).unwrap();
        assert_eq!((b.width, b.height), (2, 1));
        let p = b.pixels().unwrap();
        assert_eq!(p.rgba, px);
        assert_eq!(p.at(1, 0), [0.0, 1.0, 0.0, 128.0 / 255.0]);
        assert_eq!(p.at(-5, 9), [1.0, 0.0, 0.0, 1.0], "clamped to the edge");
        let json = serde_json::to_string(&b).unwrap();
        let back: Bitmap = serde_json::from_str(&json).unwrap();
        assert_eq!(back, b);
        assert_eq!(back.pixels().unwrap().rgba, px, "decoded again after loading");
        assert!(Bitmap::from_png(BitmapId(1), "x", b"not a png".to_vec()).is_none());
        // Images in general: PNG passes through, other formats are told apart from damage.
        assert_eq!(Bitmap::from_image(BitmapId(4), "y", png_of(2, 1, &px)).unwrap().pixels().unwrap().rgba, px);
        assert_eq!(image_to_png(b"GIF89a".to_vec()).err(), Some(ImageError::UnknownFormat));
        assert_eq!(image_to_png(vec![0xff, 0xd8, 0xff, 0xe0, 0, 1]).err(), Some(ImageError::Unreadable));
    }

    /// A CMYK JPEG gives the inks' colours (zune-jpeg 0.5, which Ani used for damaged JPEGs until the
    /// house-crate migration, garbled every CMYK file asked for RGBA).
    #[test]
    fn a_cmyk_jpeg_reads_as_its_inks() {
        // 16×16: cyan, magenta, yellow and grey (K) quarters, as CMYK ink amounts.
        let (w, h) = (16u16, 16u16);
        let mut cmyk = Vec::new();
        for y in 0..h {
            for x in 0..w {
                cmyk.extend_from_slice(match (x < 8, y < 8) {
                    (true, true) => &[255, 0, 0, 0],
                    (false, true) => &[0, 255, 0, 0],
                    (true, false) => &[0, 0, 255, 0],
                    (false, false) => &[0, 0, 0, 128],
                });
            }
        }
        let mut jpeg = Vec::new();
        rusty_jpeg::encode::Encoder::new(&mut jpeg, 95).encode(&cmyk, w, h, rusty_jpeg::encode::ColorType::Cmyk).unwrap();
        let (a, aw, ah) = jpeg_rgba(&jpeg).expect("rusty_jpeg reads CMYK");
        assert_eq!((aw, ah), (16, 16));
        let px = |v: &[u8], x: usize, y: usize| -> [u8; 4] { let i = (y * 16 + x) * 4; [v[i], v[i + 1], v[i + 2], v[i + 3]] };
        let near = |p: [u8; 4], want: [u8; 3]| p[..3].iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 16) && p[3] == 255;
        assert!(near(px(&a, 3, 3), [0, 255, 255]), "cyan {:?}", px(&a, 3, 3));
        assert!(near(px(&a, 12, 3), [255, 0, 255]), "magenta {:?}", px(&a, 12, 3));
        assert!(near(px(&a, 3, 12), [255, 255, 0]), "yellow {:?}", px(&a, 3, 12));
        assert!(near(px(&a, 12, 12), [127, 127, 127]), "grey {:?}", px(&a, 12, 12));
        // Cut short, it still opens, in the same colours above the cut (zune-jpeg 0.5 garbled this
        // one even where Ani asked it for RGB: the file Ani -1 fixed, `cmyk_trunc.jpg`).
        let (_, data) = first_scan(&jpeg);
        let cut = &jpeg[..data + (jpeg.len() - data) / 2];
        let (b, bw, bh) = jpeg_rgba(cut).expect("a CMYK file cut short opens");
        assert_eq!((bw, bh), (16, 16));
        assert!(near(px(&b, 3, 3), [0, 255, 255]), "cyan after the cut {:?}", px(&b, 3, 3));
    }

    /// A 64×64 colour gradient as JPEG, with a restart marker after every MCU when `restart`.
    fn gradient_jpeg(restart: bool) -> Vec<u8> {
        let mut rgb = Vec::new();
        for y in 0..64u32 {
            for x in 0..64u32 {
                rgb.extend_from_slice(&[(x * 4) as u8, (y * 4) as u8, ((x + y) * 2) as u8]);
            }
        }
        let mut out = Vec::new();
        let mut enc = rusty_jpeg::encode::Encoder::new(&mut out, 90);
        if restart {
            enc.set_restart_interval(1);
        }
        enc.encode(&rgb, 64, 64, rusty_jpeg::encode::ColorType::Rgb).unwrap();
        out
    }

    /// Offsets of the first SOS marker and of the first byte of its entropy-coded data.
    fn first_scan(j: &[u8]) -> (usize, usize) {
        let sos = j.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        (sos, sos + 2 + usize::from(u16::from_be_bytes([j[sos + 2], j[sos + 3]])))
    }

    /// Damaged JPEGs open: rusty_jpeg 0.4.14 recovers them itself, where Ani sent every JPEG
    /// rusty_jpeg 0.4.7 refused to zune-jpeg (upstream AniCraft's decoder for all), which recovers
    /// damaged files too.
    #[test]
    fn a_damaged_jpeg_still_opens() {
        let whole = gradient_jpeg(false);
        let (picture, w, h) = jpeg_rgba(&whole).unwrap();
        assert_eq!((w, h), (64, 64));
        // Only the end-of-image marker missing: the same picture.
        assert_eq!(jpeg_rgba(&whole[..whole.len() - 2]).unwrap().0, picture);
        // Cut in the middle of the scan: opens at full size, the rows above the cut as they were.
        let (sos, data) = first_scan(&whole);
        let cut = &whole[..data + (whole.len() - data) / 2];
        let (part, pw, ph) = jpeg_rgba(cut).expect("a file cut short opens");
        assert_eq!((pw, ph), (64, 64));
        assert_eq!(part[..64 * 4 * 8], picture[..64 * 4 * 8], "the first row of blocks is intact");
        // Bytes between two segments: skipped, the same picture.
        let stray = [&whole[..sos], &[0x5A; 16][..], &whole[sos..]].concat();
        assert_eq!(jpeg_rgba(&stray).unwrap().0, picture);
        // Entropy data of all one bits (no Huffman code is all ones) and restart markers out of
        // step: repaired, still a 64×64 picture.
        let mut bad_code = whole.clone();
        for i in (data + 8..data + 40).step_by(2) {
            bad_code[i] = 0xFF;
            bad_code[i + 1] = 0x00;
        }
        assert_eq!(jpeg_rgba(&bad_code).map(|(_, w, h)| (w, h)), Ok((64, 64)));
        let mut swapped = gradient_jpeg(true);
        let (_, data) = first_scan(&swapped);
        let rst: Vec<usize> = (data..swapped.len() - 1).filter(|&i| swapped[i] == 0xFF && (0xD0..=0xD7).contains(&swapped[i + 1])).take(2).collect();
        assert_eq!(rst.len(), 2);
        swapped.swap(rst[0] + 1, rst[1] + 1);
        assert_eq!(jpeg_rgba(&swapped).map(|(_, w, h)| (w, h)), Ok((64, 64)));
        // Through the import path too.
        assert!(Bitmap::from_image(BitmapId(5), "cut", cut.to_vec()).is_ok());
    }

    /// A file cut right after its scan header (no image data at all), which rusty_jpeg 0.4.14
    /// refuses even when recovering, still opens through the zune-jpeg fallback, as it did before.
    #[test]
    fn a_jpeg_cut_right_after_its_scan_header_opens_as_before() {
        let whole = gradient_jpeg(false);
        let (_, data) = first_scan(&whole);
        let cut = whole[..data].to_vec();
        assert!(jpeg_rgba(&cut).is_err(), "rusty_jpeg refuses it");
        let png = image_to_png(cut).expect("opens through zune-jpeg");
        let px = decode_png(&png).unwrap();
        assert_eq!((px.width, px.height), (64, 64));
    }

    /// A 12-bit JPEG opens at the brightness of the same picture at 8 bits (rusty_jpeg 0.4.7
    /// refused 12-bit DCT, and so did zune-jpeg). The two files are rusty_jpeg 0.4.14's fixtures,
    /// written by libjpeg-turbo 3.1.0 from one synthetic 35×23 picture with different noise.
    #[test]
    fn a_twelve_bit_jpeg_opens_at_its_brightness() {
        let data = |name: &str| std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).expect(name);
        let (p12, w12, h12) = jpeg_rgba(&data("seq12_420_huffman.jpg")).expect("12-bit DCT opens");
        let (p8, w8, h8) = jpeg_rgba(&data("seq8_420_huffman.jpg")).expect("8-bit opens");
        assert_eq!((w12, h12, w8, h8), (35, 23, 35, 23));
        for c in 0..3 {
            let mean = |p: &[u8]| p.iter().skip(c).step_by(4).map(|&v| f64::from(v)).sum::<f64>() / (35.0 * 23.0);
            let (a, b) = (mean(&p12), mean(&p8));
            // Unscaled 12-bit samples cut to their top byte would average about 8.
            assert!((a - b).abs() < 12.0, "channel {c}: 12-bit mean {a:.1}, 8-bit mean {b:.1}");
        }
        assert!(p12.iter().skip(3).step_by(4).all(|&a| a == 255));
    }

    /// A JPEG whose header says it is wider than [`MAX_BITMAP_EDGE`] is refused from its header.
    #[test]
    fn a_jpeg_too_large_is_refused_from_its_header() {
        let mut big = gradient_jpeg(false);
        let sof = big.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        // SOF0: length (2), precision (1), height (2), width (2).
        big[sof + 7..sof + 9].copy_from_slice(&9000u16.to_be_bytes());
        assert_eq!(image_to_png(big).err(), Some(ImageError::BadSize));
    }
}
