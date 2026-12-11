//! Photos (feature `photos`, native only): a decoder the apps share, and (with
//! `mirror`) [`FullPhotos`], the full-size photos of the viewers kept on disk.
//!
//! The decoder is pure: bytes in, pixels out ([`decode`]), in RGBA or BGRA
//! ([`PixelLayout`], GPUI keeps BGRA). JPEG, PNG, WebP, GIF (its first frame), BMP and
//! TIFF through the `image` crate, with their EXIF orientation applied; HEIC with
//! `heic-rs` (feature `heic`, its rotation, mirror and crop applied) and AVIF with
//! `avif-decode` (feature `avif`), both pure Rust. Photos that say they are Display P3
//! (iPhone HEIC and JPEG photos) are turned to sRGB: apps draw 8-bit sRGB. Photos
//! bigger than the options' bounds are scaled down ([`fit_within`], by
//! `fast_image_resize`). [`encode_jpeg`] writes pixels back as a JPEG. Decoding takes
//! time and memory: call it on a background thread.
//!
//! The header helpers ([`sniff_extension`], [`image_size`], [`is_heic`],
//! [`is_avif`]) read the first bytes only. [`full_query`] is the query a viewer asks
//! a photo's full file with.

#[cfg(feature = "mirror")]
mod cache;
#[cfg(test)]
mod tests;

#[cfg(feature = "mirror")]
pub use cache::{
    CONCURRENT, DEFAULT_MAX_BYTES, DISPLAYABLE_MAX_PIXELS, DISPLAYABLE_QUALITY, FullPhoto,
    FullPhotos, FullPhotosOptions, OnFullPhoto, StoreMode, version_key,
};

use std::io::Cursor;
use std::sync::LazyLock;

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder};
use rayon::prelude::*;

use crate::types::media::{Media, MediaFileQuery};

/// Longest side of a full-size photo once decoded, by default. GPU textures stop at
/// 16384.
pub const MAX_SIDE: u32 = 8192;
/// Most pixels of a full-size photo once decoded, by default (32 MP is 128 MB in
/// memory).
pub const MAX_PIXELS: u64 = 32_000_000;
/// Most pixels a HEIC file may decode to before it is scaled down: 512 MB in four
/// channels, the `image` crate's own allocation limit. A 48 MP iPhone photo fits.
#[cfg(feature = "heic")]
const HEIC_MAX_PIXELS: u64 = 128_000_000;

/// The order of a pixel's four bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PixelLayout {
    /// Red, green, blue, alpha.
    #[default]
    Rgba,
    /// Blue, green, red, alpha (GPUI's).
    Bgra,
}

impl PixelLayout {
    /// The byte of red and of blue in a pixel.
    fn red_blue(self) -> (usize, usize) {
        match self {
            PixelLayout::Rgba => (0, 2),
            PixelLayout::Bgra => (2, 0),
        }
    }
}

/// How [`decode`] gives a photo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeOptions {
    pub layout: PixelLayout,
    /// A photo with a longer side is scaled down to it.
    pub max_side: u32,
    /// A photo with more pixels is scaled down to them.
    pub max_pixels: u64,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        DecodeOptions {
            layout: PixelLayout::Rgba,
            max_side: MAX_SIDE,
            max_pixels: MAX_PIXELS,
        }
    }
}

impl DecodeOptions {
    /// The default bounds, in `layout`.
    pub fn new(layout: PixelLayout) -> Self {
        DecodeOptions {
            layout,
            ..Default::default()
        }
    }
}

/// A decoded photo: `width × height` pixels of four bytes, row after row, in
/// `layout`'s order. 8-bit sRGB; alpha not premultiplied.
#[derive(Clone, PartialEq, Eq)]
pub struct DecodedPhoto {
    pub width: u32,
    pub height: u32,
    pub layout: PixelLayout,
    pub pixels: Vec<u8>,
}

impl std::fmt::Debug for DecodedPhoto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedPhoto")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("layout", &self.layout)
            .finish_non_exhaustive()
    }
}

impl DecodedPhoto {
    /// `pixels` as a photo, `None` when it is not `width × height` four-byte pixels.
    pub fn new(width: u32, height: u32, layout: PixelLayout, pixels: Vec<u8>) -> Option<Self> {
        let expected = u64::from(width) * u64::from(height) * 4;
        (pixels.len() as u64 == expected).then_some(DecodedPhoto {
            width,
            height,
            layout,
            pixels,
        })
    }

    /// The pixel at `x`, `y`, in the photo's layout.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let at = (y as usize * self.width as usize + x as usize) * 4;
        self.pixels.get(at..at + 4)?.try_into().ok()
    }

    /// The photo in `layout`, its red and blue swapped when it differs.
    pub fn into_layout(mut self, layout: PixelLayout) -> Self {
        if layout != self.layout {
            for pixel in self.pixels.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            self.layout = layout;
        }
        self
    }

    /// The photo scaled down to fit `max_side` and `max_pixels`, or as it is when it
    /// fits (or when scaling fails).
    pub fn scale_down(self, max_side: u32, max_pixels: u64) -> Self {
        match fit_within(self.width, self.height, max_side, max_pixels) {
            Some((width, height)) => resize(&self, width, height).unwrap_or(self),
            None => self,
        }
    }
}

/// An AVIF file: an ISO BMFF `ftyp` box with an AVIF brand, major or compatible.
pub fn is_avif(bytes: &[u8]) -> bool {
    const AV1: [&[u8; 4]; 2] = [b"avif", b"avis"];
    ftyp_brands(bytes).is_some_and(|brands| brands.iter().any(|brand| AV1.contains(brand)))
}

/// A HEIC or HEIF file coded in HEVC: an ISO BMFF `ftyp` box with an HEVC brand,
/// major or compatible, and no AVIF one. The generic `mif1` and `msf1` brands, which
/// AVIF files carry too, say neither.
pub fn is_heic(bytes: &[u8]) -> bool {
    const HEVC: [&[u8; 4]; 6] = [b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx"];
    !is_avif(bytes)
        && ftyp_brands(bytes).is_some_and(|brands| brands.iter().any(|brand| HEVC.contains(brand)))
}

/// The brands of a file's `ftyp` box: the major one, then the compatible ones.
fn ftyp_brands(bytes: &[u8]) -> Option<Vec<&[u8; 4]>> {
    if bytes.get(4..8) != Some(b"ftyp") {
        return None;
    }
    let size = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    let ftyp = bytes.get(8..size.min(bytes.len()))?;
    // The major brand, the minor version, then the compatible brands.
    let words = ftyp.as_chunks::<4>().0;
    Some(
        (words.first().into_iter())
            .chain(words.get(2..).unwrap_or_default())
            .collect(),
    )
}

/// The extension of an image file, from its first bytes: `jpg`, `png`, `webp`,
/// `gif`, `bmp`, `tif`, `avif`, `heic`, else `img`.
pub fn sniff_extension(bytes: &[u8]) -> &'static str {
    match bytes {
        [0xff, 0xd8, 0xff, ..] => "jpg",
        [0x89, b'P', b'N', b'G', ..] => "png",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "webp",
        [b'G', b'I', b'F', b'8', ..] => "gif",
        [b'B', b'M', ..] => "bmp",
        [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => "tif",
        _ if is_avif(bytes) => "avif",
        _ if is_heic(bytes) => "heic",
        _ => "img",
    }
}

/// Whether any image view reads the file as it is: JPEG, PNG, WebP or GIF (an Exact
/// app's image element, a browser's).
pub fn displayable_as_is(bytes: &[u8]) -> bool {
    matches!(sniff_extension(bytes), "jpg" | "png" | "webp" | "gif")
}

/// The size an image shows at, from its header: a JPEG's turned by its EXIF
/// orientation (the decoder turns it so), a PNG's, a WebP's, a GIF's. `None` for
/// other formats.
pub fn image_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let be16 = |b: &[u8], at: usize| -> Option<u32> {
        Some(u32::from(u16::from_be_bytes([
            *b.get(at)?,
            *b.get(at + 1)?,
        ])))
    };
    let le16 = |b: &[u8], at: usize| -> Option<u32> {
        Some(u32::from(u16::from_le_bytes([
            *b.get(at)?,
            *b.get(at + 1)?,
        ])))
    };
    let le24 = |b: &[u8], at: usize| -> Option<u32> {
        Some(u32::from_le_bytes([
            *b.get(at)?,
            *b.get(at + 1)?,
            *b.get(at + 2)?,
            0,
        ]))
    };
    match sniff_extension(bytes) {
        "png" => {
            let w = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
            let h = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
            Some((w, h))
        }
        "gif" => Some((le16(bytes, 6)?, le16(bytes, 8)?)),
        "webp" => match bytes.get(12..16)? {
            b"VP8X" => Some((le24(bytes, 24)? + 1, le24(bytes, 27)? + 1)),
            b"VP8 " => Some((le16(bytes, 26)? & 0x3fff, le16(bytes, 28)? & 0x3fff)),
            b"VP8L" => {
                let b = bytes.get(21..25)?;
                let bits = u32::from_le_bytes(b.try_into().ok()?);
                Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
            }
            _ => None,
        },
        "jpg" => {
            let mut at = 2;
            let mut orientation = 1;
            loop {
                if *bytes.get(at)? != 0xff {
                    return None;
                }
                let marker = *bytes.get(at + 1)?;
                if marker == 0xff {
                    at += 1;
                    continue;
                }
                let length = be16(bytes, at + 2)? as usize;
                let segment = bytes.get(at + 4..at + 2 + length)?;
                match marker {
                    0xe1 if segment.starts_with(b"Exif\0\0") => {
                        orientation = segment.get(6..).and_then(exif_orientation).unwrap_or(1);
                    }
                    0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                        let (h, w) = (be16(segment, 1)?, be16(segment, 3)?);
                        return Some(if orientation >= 5 { (h, w) } else { (w, h) });
                    }
                    _ => {}
                }
                at += 2 + length;
            }
        }
        _ => None,
    }
}

/// The orientation tag (0x0112) of a TIFF block of EXIF data.
fn exif_orientation(tiff: &[u8]) -> Option<u16> {
    let little = match tiff.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let b = [*tiff.get(at)?, *tiff.get(at + 1)?];
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(at..at + 4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    let ifd = u32_at(4)? as usize;
    let entries = u16_at(ifd)? as usize;
    (0..entries).find_map(|i| {
        let entry = ifd + 2 + i * 12;
        (u16_at(entry)? == 0x0112).then(|| u16_at(entry + 8))?
    })
}

/// The query a viewer asks a photo's full file with ([`LibraryApi::get_media`]
/// (crate::LibraryApi::get_media)). The server converts what an app cannot decode
/// (RAW...) to WebP (`unsupportedMime=all`), slowly; it cannot in an encrypted
/// (`crypted`) library, where the file comes as it is. HEIC and HEIF come as they are
/// when the app decodes them (`decodes_heic`), and AVIF when this build decodes it
/// (feature `avif`).
pub fn full_query(media: &Media, crypted: bool, decodes_heic: bool) -> MediaFileQuery {
    let mime = media.mimetype.to_ascii_lowercase();
    let heic = mime.starts_with("image/heic") || mime.starts_with("image/heif");
    let avif = mime.starts_with("image/avif");
    let decoded_here = (heic && decodes_heic) || (avif && cfg!(feature = "avif"));
    MediaFileQuery {
        unsupported_mime: if crypted || decoded_here {
            Vec::new()
        } else {
            vec!["all".to_owned()]
        },
        ..Default::default()
    }
}

/// Decodes a photo: JPEG, PNG, WebP, GIF (its first frame), BMP, TIFF, AVIF (feature
/// `avif`) or HEIC (feature `heic`). The EXIF orientation is applied (in HEIC, its own
/// rotation, mirror and crop), Display P3 is turned to sRGB, and photos bigger than
/// `options`' bounds are scaled down. The error says why it failed.
pub fn decode(bytes: &[u8], options: &DecodeOptions) -> Result<DecodedPhoto, String> {
    // AVIF first: its files may carry the generic HEIF brands too.
    if is_avif(bytes) {
        return decode_avif(bytes, options);
    }
    if is_heic(bytes) {
        return decode_heic(bytes, options);
    }
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    if reader.format().is_none() {
        return Err("this image format cannot be shown".to_owned());
    }
    let mut decoder = reader.into_decoder().map_err(|error| error.to_string())?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    // iPhone JPEGs carry a Display P3 profile, as their HEIC photos do.
    let p3 = decoder
        .icc_profile()
        .ok()
        .flatten()
        .is_some_and(|icc| icc_is_p3(&icc));
    let mut image = DynamicImage::from_decoder(decoder).map_err(|error| error.to_string())?;
    image.apply_orientation(orientation);
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    let photo = DecodedPhoto::new(width, height, PixelLayout::Rgba, rgba.into_raw())
        .ok_or_else(|| "this image cannot be decoded".to_owned())?;
    Ok(finish(photo, p3, options))
}

/// Scaled down to `options`' bounds, in their layout, turned to sRGB once scaled down
/// (fewer pixels to convert) when `p3`.
fn finish(photo: DecodedPhoto, p3: bool, options: &DecodeOptions) -> DecodedPhoto {
    let mut photo = photo
        .scale_down(options.max_side, options.max_pixels)
        .into_layout(options.layout);
    if p3 {
        p3_to_srgb(&mut photo.pixels, photo.width, photo.layout);
    }
    photo
}

/// Decodes a HEIC photo with `heic-rs`, with its rotation, mirror and crop applied.
#[cfg(feature = "heic")]
fn decode_heic(bytes: &[u8], options: &DecodeOptions) -> Result<DecodedPhoto, String> {
    let layout = match options.layout {
        PixelLayout::Rgba => heic_rs::PixelLayout::Rgba8,
        PixelLayout::Bgra => heic_rs::PixelLayout::Bgra8,
    };
    let heic_options = heic_rs::DecodeOptions::default()
        .with_layout(layout)
        .with_max_pixels(Some(HEIC_MAX_PIXELS))
        .with_transforms(true);
    let decoded = heic_rs::decode(bytes, &heic_options)
        .map_err(|error| format!("this HEIC image cannot be decoded: {error}"))?;
    let photo = DecodedPhoto::new(decoded.width, decoded.height, options.layout, decoded.data)
        .ok_or_else(|| "this HEIC image cannot be decoded".to_owned())?;
    Ok(finish(photo, heic_is_p3(bytes), options))
}

#[cfg(not(feature = "heic"))]
fn decode_heic(_: &[u8], _: &DecodeOptions) -> Result<DecodedPhoto, String> {
    Err("HEIC photos cannot be decoded in this build (feature `heic`)".to_owned())
}

/// `colour_primaries` of Display P3 (SMPTE EG 432-1: P3 with a D65 white), in `nclx`
/// and in HEVC.
#[cfg(feature = "heic")]
const P3_PRIMARIES: u16 = 12;

/// Whether a HEIC file says its pixels are Display P3, read as a colour-managed viewer
/// reads it: its ICC profile when it has one, else its `nclx` colour box, else the
/// colour description of its HEVC stream.
///
/// iPhones attach a Display P3 ICC profile; most also write the primaries in the
/// stream, but not all (iOS 12, some iOS 16 photos say "unspecified" there).
#[cfg(feature = "heic")]
fn heic_is_p3(bytes: &[u8]) -> bool {
    let Ok(file) = heic_rs::context::Context::open(bytes) else {
        return false;
    };
    let item = file.meta.primary;
    if let Ok(Some(icc)) = file.declared_icc(item) {
        return icc_is_p3(icc);
    }
    if let Ok(Some(nclx)) = file.declared_nclx(item) {
        return nclx.primaries == P3_PRIMARIES;
    }
    // A grid has no stream of its own: its first tile speaks for all.
    let coded = match file.grid(item) {
        Ok(Some((_, tiles))) => tiles.first().and_then(|tile| file.props(*tile).ok()),
        Ok(None) => file.props(item).ok(),
        Err(_) => None,
    };
    coded
        .and_then(|props| props.hvcc)
        .and_then(|hvcc| heic_rs::hevc::video_signal(&hvcc.parameter_sets()).ok()?)
        .and_then(|signal| signal.description)
        .is_some_and(|[primaries, ..]| u16::from(primaries) == P3_PRIMARIES)
}

/// Whether an ICC profile has the Display P3 primaries: its red, green and blue
/// colorants (`rXYZ`, `gXYZ`, `bXYZ`, adapted to D50 as in any ICC profile), whatever
/// its name.
fn icc_is_p3(icc: &[u8]) -> bool {
    const P3: [(&[u8; 4], [f64; 3]); 3] = [
        (b"rXYZ", [0.5151, 0.2412, -0.0011]),
        (b"gXYZ", [0.2920, 0.6922, 0.0419]),
        (b"bXYZ", [0.1571, 0.0666, 0.7841]),
    ];
    P3.iter().all(|(tag, expected)| {
        icc_xyz(icc, tag).is_some_and(|xyz| {
            xyz.iter()
                .zip(expected)
                .all(|(value, expected)| (value - expected).abs() < 0.005)
        })
    })
}

/// The value of an ICC tag of type `XYZ ` (signature, 4 reserved bytes, then X, Y
/// and Z in s15.16).
fn icc_xyz(icc: &[u8], tag: &[u8; 4]) -> Option<[f64; 3]> {
    let u32_at = |bytes: &[u8], at: usize| -> Option<u32> {
        Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    };
    // The tag table follows the 128-byte header: a count, then 12 bytes a tag
    // (signature, offset, size).
    let count = u32_at(icc, 128)? as usize;
    let entry = (0..count.min(256))
        .map(|ix| 132 + ix * 12)
        .find(|&at| icc.get(at..at + 4) == Some(&tag[..]))?;
    let data = icc.get(u32_at(icc, entry + 4)? as usize..)?;
    if data.get(..4)? != b"XYZ " {
        return None;
    }
    let fixed = |at: usize| Some(f64::from(u32_at(data, at)? as i32) / 65536.0);
    Some([fixed(8)?, fixed(12)?, fixed(16)?])
}

/// Bits of the linear light values the P3 to sRGB pass works in.
const LINEAR_BITS: u32 = 14;
const LINEAR_MAX: i32 = (1 << LINEAR_BITS) - 1;

/// Tables to turn Display P3 pixels into sRGB. Both use the sRGB transfer curve, so
/// only the primaries change, by a 3×3 matrix in linear light. Colours sRGB cannot
/// show are clipped.
struct P3ToSrgb {
    /// 8-bit encoded value to linear light, out of [`LINEAR_MAX`].
    to_linear: [i32; 256],
    /// Linear light, out of [`LINEAR_MAX`], to its 8-bit sRGB value.
    to_srgb: Box<[u8; LINEAR_MAX as usize + 1]>,
    /// P3 to sRGB in linear light, in 1/4096: rows red, green, blue of the result.
    matrix: [[i32; 3]; 3],
}

static P3_TO_SRGB: LazyLock<P3ToSrgb> = LazyLock::new(|| {
    let decode = |v: f64| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let encode = |v: f64| {
        if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
    };
    let linear_max = f64::from(LINEAR_MAX);
    let to_linear = std::array::from_fn(|v| (decode(v as f64 / 255.0) * linear_max).round() as i32);
    let to_srgb = Box::new(std::array::from_fn(|v| {
        (encode(v as f64 / linear_max) * 255.0).round() as u8
    }));
    let exact: [[f64; 3]; 3] = [
        [1.224_940_1, -0.224_940_4, 0.0],
        [-0.042_056_9, 1.042_057_1, 0.0],
        [-0.019_637_6, -0.078_636_1, 1.098_273_5],
    ];
    let mut matrix = exact.map(|row| row.map(|c| (c * 4096.0).round() as i32));
    // Each row sums to 4096 exactly once rounded, so greys stay grey.
    for (ix, row) in matrix.iter_mut().enumerate() {
        let sum = row.iter().sum::<i32>();
        if let Some(diagonal) = row.get_mut(ix) {
            *diagonal += 4096 - sum;
        }
    }
    P3ToSrgb {
        to_linear,
        to_srgb,
        matrix,
    }
});

/// Turns Display P3 pixels in `layout`, `width` a row, into sRGB in place, by bands of
/// rows on rayon's threads. Alpha is kept.
fn p3_to_srgb(pixels: &mut [u8], width: u32, layout: PixelLayout) {
    let tables = &*P3_TO_SRGB;
    let (red, blue) = layout.red_blue();
    let band = (width as usize * 4 * 16).max(4);
    let to_srgb = |row: &[i32; 3], [r, g, b]: [i32; 3]| {
        let v = (row[0] * r + row[1] * g + row[2] * b + 2048) >> 12;
        tables
            .to_srgb
            .get(v.clamp(0, LINEAR_MAX) as usize)
            .copied()
            .unwrap_or(u8::MAX)
    };
    pixels.par_chunks_mut(band).for_each(|rows| {
        for px in rows.as_chunks_mut::<4>().0 {
            let linear = px.map(|c| tables.to_linear[usize::from(c)]);
            let rgb = [linear[red], linear[1], linear[blue]];
            let [to_r, to_g, to_b] = &tables.matrix;
            px[red] = to_srgb(to_r, rgb);
            px[1] = to_srgb(to_g, rgb);
            px[blue] = to_srgb(to_b, rgb);
        }
    });
}

/// The size to scale `width × height` down to, to stay within `max_side` and
/// `max_pixels`, keeping its aspect. `None` when it already fits.
pub fn fit_within(width: u32, height: u32, max_side: u32, max_pixels: u64) -> Option<(u32, u32)> {
    let pixels = u64::from(width) * u64::from(height);
    let longest = width.max(height);
    if longest <= max_side && pixels <= max_pixels {
        return None;
    }
    let by_side = f64::from(max_side) / f64::from(longest);
    let by_pixels = (max_pixels as f64 / pixels as f64).sqrt();
    let scale = by_side.min(by_pixels);
    let scaled = |side: u32| ((f64::from(side) * scale).floor() as u32).max(1);
    Some((scaled(width), scaled(height)))
}

/// The size `width × height` shrinks to for its shorter side to be `side`, or `None`
/// when it is not longer: it still covers a `side` square (a grid's cell).
pub fn cover_size(width: u32, height: u32, side: u32) -> Option<(u32, u32)> {
    cover_box(width, height, side, side)
}

/// The smallest size `width × height` shrinks to that still covers a `box_width ×
/// box_height` box, keeping its ratio (the other side rounded up), or `None` when it
/// would not shrink. A `box_height` of 0 fits the width only.
pub fn cover_box(width: u32, height: u32, box_width: u32, box_height: u32) -> Option<(u32, u32)> {
    let (width, height) = (width.max(1), height.max(1));
    // The side the box binds: the one scaled down the least.
    let (length, target) =
        if u64::from(box_width) * u64::from(height) >= u64::from(box_height) * u64::from(width) {
            (width, box_width)
        } else {
            (height, box_height)
        };
    if length <= target {
        return None;
    }
    let scaled = |side: u32| {
        ((u64::from(side) * u64::from(target)).div_ceil(u64::from(length)) as u32).max(1)
    };
    Some((scaled(width), scaled(height)))
}

/// `photo` resized to `width × height` with a bilinear filter, by `fast_image_resize`:
/// SIMD, on rayon's threads (a 48 MP photo to 32 MP takes 0.1 s in a release build,
/// where the `image` crate takes 1.6 s). The four channels are treated alike, so
/// both layouts work; alpha is not premultiplied (photos are opaque).
pub fn resize(photo: &DecodedPhoto, width: u32, height: u32) -> Result<DecodedPhoto, String> {
    use fast_image_resize::images::{Image as Pixels, ImageRef};
    use fast_image_resize::{FilterType as Filter, PixelType, ResizeAlg, ResizeOptions, Resizer};

    let (width, height) = (width.max(1), height.max(1));
    let source = ImageRef::new(photo.width, photo.height, &photo.pixels, PixelType::U8x4)
        .map_err(|error| error.to_string())?;
    let mut target = Pixels::new(width, height, PixelType::U8x4);
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(Filter::Bilinear))
        .use_alpha(false);
    Resizer::new()
        .resize(&source, &mut target, &options)
        .map_err(|error| error.to_string())?;
    DecodedPhoto::new(width, height, photo.layout, target.into_vec())
        .ok_or_else(|| "the photo could not be resized".to_owned())
}

/// `photo` as a JPEG of `quality` (1 to 100; 90 keeps a photo's detail). Alpha is
/// dropped: JPEG has none.
pub fn encode_jpeg(photo: &DecodedPhoto, quality: u8) -> Result<Vec<u8>, String> {
    use image::ImageEncoder as _;

    let (red, blue) = photo.layout.red_blue();
    let rgb: Vec<u8> = (photo.pixels.as_chunks::<4>().0.iter())
        .flat_map(|px| [px[red], px[1], px[blue]])
        .collect();
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality.clamp(1, 100))
        .write_image(
            &rgb,
            photo.width,
            photo.height,
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|error| format!("the photo could not be encoded: {error}"))?;
    Ok(bytes)
}

/// Decodes an AVIF file. 16-bit images (10 and 12-bit AVIF) are cut to 8 bits.
#[cfg(feature = "avif")]
fn decode_avif(bytes: &[u8], options: &DecodeOptions) -> Result<DecodedPhoto, String> {
    use avif_decode::{Decoder, Image as Avif};

    let failed = |error: avif_decode::Error| format!("this AVIF image cannot be decoded: {error}");
    let layout = options.layout;
    let high = |c: u16| (c >> 8) as u8;
    let image = Decoder::from_avif(bytes)
        .map_err(failed)?
        .to_image()
        .map_err(failed)?;
    let (width, height, pixels) = match image {
        Avif::Rgb8(img) => {
            let (buf, w, h) = img.into_contiguous_buf();
            (
                w,
                h,
                to_pixels(bytemuck::cast_slice(&buf), 3, layout, |c| c),
            )
        }
        Avif::Rgba8(img) => {
            let (buf, w, h) = img.into_contiguous_buf();
            (
                w,
                h,
                to_pixels(bytemuck::cast_slice(&buf), 4, layout, |c| c),
            )
        }
        Avif::Gray8(img) => {
            let (buf, w, h) = img.into_contiguous_buf();
            (
                w,
                h,
                to_pixels(bytemuck::cast_slice(&buf), 1, layout, |c| c),
            )
        }
        Avif::Rgb16(img) => {
            let (buf, w, h) = img.into_contiguous_buf();
            (w, h, to_pixels(bytemuck::cast_slice(&buf), 3, layout, high))
        }
        Avif::Rgba16(img) => {
            let (buf, w, h) = img.into_contiguous_buf();
            (w, h, to_pixels(bytemuck::cast_slice(&buf), 4, layout, high))
        }
        Avif::Gray16(img) => {
            let (buf, w, h) = img.into_contiguous_buf();
            (w, h, to_pixels(bytemuck::cast_slice(&buf), 1, layout, high))
        }
    };
    let size = |side: usize| u32::try_from(side).map_err(|error| error.to_string());
    let photo = DecodedPhoto::new(size(width)?, size(height)?, layout, pixels)
        .ok_or_else(|| "this AVIF image cannot be decoded".to_owned())?;
    Ok(finish(photo, false, options))
}

#[cfg(not(feature = "avif"))]
fn decode_avif(_: &[u8], _: &DecodeOptions) -> Result<DecodedPhoto, String> {
    Err("AVIF photos cannot be decoded in this build (feature `avif`)".to_owned())
}

/// Gray, RGB or RGBA components to four-byte pixels in `layout`.
#[cfg(feature = "avif")]
fn to_pixels<T: Copy>(
    components: &[T],
    channels: usize,
    layout: PixelLayout,
    to_u8: impl Fn(T) -> u8,
) -> Vec<u8> {
    let (red, blue) = layout.red_blue();
    let mut pixels = vec![u8::MAX; components.len() / channels * 4];
    for (out, px) in
        (pixels.as_chunks_mut::<4>().0.iter_mut()).zip(components.chunks_exact(channels))
    {
        match px {
            [v] => out[..3].fill(to_u8(*v)),
            [r, g, b, rest @ ..] => {
                out[red] = to_u8(*r);
                out[1] = to_u8(*g);
                out[blue] = to_u8(*b);
                if let Some(a) = rest.first() {
                    out[3] = to_u8(*a);
                }
            }
            _ => {}
        }
    }
    pixels
}
