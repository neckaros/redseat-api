//! The decoder and the header helpers.

use super::*;

#[cfg(feature = "heic")]
const P3_HEIC: &[u8] = include_bytes!("../../../tests/fixtures/p3.heic");
#[cfg(feature = "heic")]
const SRGB_HEIC: &[u8] = include_bytes!("../../../tests/fixtures/srgb.heic");
const RGB_AVIF: &[u8] = include_bytes!("../../../tests/fixtures/rgb.avif");
#[cfg(feature = "avif")]
const ALPHA_AVIF: &[u8] = include_bytes!("../../../tests/fixtures/alpha.avif");

fn bgra() -> DecodeOptions {
    DecodeOptions::new(PixelLayout::Bgra)
}

/// An `ftyp` box with these brands: major, then compatible.
fn ftyp(major: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
    let size = 16 + 4 * compatible.len() as u32;
    let mut bytes = size.to_be_bytes().to_vec();
    bytes.extend_from_slice(b"ftyp");
    bytes.extend_from_slice(major);
    bytes.extend_from_slice(&[0; 4]);
    for brand in compatible {
        bytes.extend_from_slice(*brand);
    }
    bytes.extend_from_slice(b"\0\0\0\x08meta");
    bytes
}

#[test]
fn detects_heic_and_avif_files() {
    assert!(is_heic(include_bytes!("../../../tests/fixtures/p3.heic")));
    assert!(is_heic(&ftyp(b"heix", &[b"mif1"])));
    // The generic brand, with an HEVC one among the compatible brands.
    assert!(is_heic(&ftyp(b"mif1", &[b"miaf", b"heic"])));
    assert!(is_heic(&ftyp(b"msf1", &[b"hevc"])));

    // AVIF is not HEIC, even with the generic brand first.
    assert!(!is_heic(RGB_AVIF));
    assert!(is_avif(RGB_AVIF));
    assert!(!is_heic(&ftyp(b"mif1", &[b"avif", b"heic"])));
    assert!(is_avif(&ftyp(b"mif1", &[b"avif", b"heic"])));
    assert!(!is_heic(&ftyp(b"mif1", &[b"miaf"])));
    assert!(!is_avif(&ftyp(b"mif1", &[b"miaf"])));
    // Nor a JPEG (some ".HEIC" files are), nor too few bytes.
    assert!(!is_heic(&[
        0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F', 0, 1
    ]));
    assert!(!is_heic(b"\0\0\0\x18ftyp"));
    assert!(!is_heic(b""));
    assert!(!is_avif(b""));
}

/// A JPEG header of `w`×`h` with an EXIF orientation.
fn jpeg_header(w: u16, h: u16, orientation: u8) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xd8];
    bytes.extend(b"\xff\xe1\0\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0");
    bytes.extend([orientation, 0, 0, 0, 0, 0, 0, 0]);
    bytes.extend([0xff, 0xc0, 0, 17, 8]);
    bytes.extend(h.to_be_bytes());
    bytes.extend(w.to_be_bytes());
    bytes.extend([3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    bytes.extend([0xff, 0xd9]);
    bytes
}

#[test]
fn sizes_and_extensions_come_from_headers() {
    assert_eq!(image_size(&jpeg_header(4000, 3000, 1)), Some((4000, 3000)));
    // Turned by its orientation.
    assert_eq!(image_size(&jpeg_header(4000, 3000, 6)), Some((3000, 4000)));
    assert_eq!(sniff_extension(&jpeg_header(1, 1, 1)), "jpg");
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend(640u32.to_be_bytes());
    png.extend(480u32.to_be_bytes());
    assert_eq!(image_size(&png), Some((640, 480)));
    assert_eq!(sniff_extension(&png), "png");
    assert_eq!(image_size(b"not an image"), None);

    assert_eq!(sniff_extension(b"RIFF\0\0\0\0WEBPVP8 "), "webp");
    assert_eq!(sniff_extension(b"GIF89a"), "gif");
    assert_eq!(sniff_extension(RGB_AVIF), "avif");
    assert_eq!(
        sniff_extension(include_bytes!("../../../tests/fixtures/srgb.heic")),
        "heic"
    );
    assert_eq!(sniff_extension(b"nothing"), "img");
    assert!(displayable_as_is(&png));
    assert!(!displayable_as_is(RGB_AVIF));
}

/// A `width × height` PNG, red on the left half and blue on the right.
fn png(width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbImage::from_fn(width, height, |x, _| {
        if x < width / 2 {
            image::Rgb([255, 0, 0])
        } else {
            image::Rgb([0, 0, 255])
        }
    });
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

#[test]
fn decodes_photos_in_either_layout() {
    let photo = decode(&png(40, 20), &bgra()).unwrap();
    assert_eq!((photo.width, photo.height), (40, 20));
    assert_eq!(photo.pixels.len(), 40 * 20 * 4);
    // Red first, in BGRA order, opaque; blue at the end.
    assert_eq!(photo.pixel(0, 0), Some([0, 0, 255, 255]));
    assert_eq!(photo.pixel(39, 19), Some([255, 0, 0, 255]));
    assert_eq!(photo.pixel(40, 0), None);

    let rgba = decode(&png(40, 20), &DecodeOptions::default()).unwrap();
    assert_eq!(rgba.layout, PixelLayout::Rgba);
    assert_eq!(rgba.pixel(0, 0), Some([255, 0, 0, 255]));
    assert_eq!(rgba.into_layout(PixelLayout::Bgra), photo);

    assert!(!decode(b"not an image", &bgra()).unwrap_err().is_empty());
}

/// A JPEG of one colour, `width × height`, with `icc` as its profile and an EXIF
/// `orientation`.
fn jpeg(rgb: [u8; 3], icc: Option<Vec<u8>>) -> Vec<u8> {
    use image::ImageEncoder as _;
    let image = image::RgbImage::from_pixel(32, 32, image::Rgb(rgb));
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100);
    if let Some(icc) = icc {
        encoder.set_icc_profile(icc).unwrap();
    }
    encoder
        .write_image(&image, 32, 32, image::ExtendedColorType::Rgb8)
        .unwrap();
    bytes
}

/// `jpeg` with an EXIF segment saying `orientation` right after its SOI marker.
fn with_orientation(jpeg: &[u8], orientation: u8) -> Vec<u8> {
    let mut bytes = jpeg[..2].to_vec();
    bytes.extend(b"\xff\xe1\0\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0");
    bytes.extend([orientation, 0, 0, 0, 0, 0, 0, 0]);
    bytes.extend_from_slice(&jpeg[2..]);
    bytes
}

#[test]
fn applies_the_exif_orientation() {
    // 64 × 32, red on the left, blue on the right; a quarter turn right (6).
    let photo = decode(&png(64, 32), &DecodeOptions::default()).unwrap();
    let plain = encode_jpeg(&photo, 95).unwrap();
    let turned = decode(&with_orientation(&plain, 6), &DecodeOptions::default()).unwrap();
    assert_eq!((turned.width, turned.height), (32, 64));
    let near = |px: [u8; 4], rgb: [u8; 3]| px.iter().zip(rgb).all(|(a, b)| a.abs_diff(b) <= 24);
    // Turned right: the left (red) goes to the top.
    assert!(near(turned.pixel(16, 2).unwrap(), [255, 0, 0]));
    assert!(near(turned.pixel(16, 61).unwrap(), [0, 0, 255]));
    assert_eq!(image_size(&with_orientation(&plain, 6)), Some((32, 64)));
}

#[cfg(feature = "heic")]
#[test]
fn decodes_heic_photos_turned() {
    // 64×32 as stored: red, green on top, blue, white below; a quarter turn left.
    let image = decode(P3_HEIC, &bgra()).unwrap();
    assert_eq!((image.width, image.height), (32, 64));
    let near = |px: Option<[u8; 4]>, bgra: [u8; 4]| {
        px.unwrap()
            .iter()
            .zip(bgra)
            .all(|(a, b)| a.abs_diff(b) <= 3)
    };
    // Pure P3 colours clip to pure sRGB ones.
    assert!(near(image.pixel(0, 0), [0, 255, 0, 255]), "green");
    assert!(near(image.pixel(31, 0), [255, 255, 255, 255]), "white");
    assert!(near(image.pixel(0, 63), [0, 0, 255, 255]), "red");
    assert!(near(image.pixel(31, 63), [255, 0, 0, 255]), "blue");
    // In RGBA too.
    let rgba = decode(P3_HEIC, &DecodeOptions::default()).unwrap();
    assert!(near(rgba.pixel(0, 63), [255, 0, 0, 255]), "red");

    // A HEIC that cannot be decoded says so.
    let mut broken = P3_HEIC.to_vec();
    broken.truncate(broken.len() - 100);
    assert!(decode(&broken, &bgra()).unwrap_err().contains("HEIC"));
}

#[cfg(feature = "heic")]
#[test]
fn converts_only_display_p3_heic() {
    // P3 said in the HEVC stream only, like an iPhone.
    assert!(heic_is_p3(P3_HEIC));
    // sRGB said in an `nclx` colour box: left as decoded, (180, 60, 60).
    assert!(!heic_is_p3(SRGB_HEIC));
    let px = decode(SRGB_HEIC, &bgra()).unwrap().pixel(10, 10).unwrap();
    assert!(
        px[2].abs_diff(180) <= 2 && px[1].abs_diff(60) <= 2 && px[0].abs_diff(60) <= 2,
        "{px:?}"
    );
}

#[cfg(not(feature = "heic"))]
#[test]
fn heic_needs_its_feature() {
    let error = decode(include_bytes!("../../../tests/fixtures/p3.heic"), &bgra()).unwrap_err();
    assert!(error.contains("heic"), "{error}");
}

/// An ICC profile with only these colorants (`XYZ ` tags).
fn icc(colorants: [[f64; 3]; 3]) -> Vec<u8> {
    let mut bytes = vec![0; 128];
    bytes.extend_from_slice(&3u32.to_be_bytes());
    for (ix, tag) in [b"rXYZ", b"gXYZ", b"bXYZ"].iter().enumerate() {
        bytes.extend_from_slice(*tag);
        bytes.extend_from_slice(&(168 + 20 * ix as u32).to_be_bytes());
        bytes.extend_from_slice(&20u32.to_be_bytes());
    }
    for xyz in colorants {
        bytes.extend_from_slice(b"XYZ \0\0\0\0");
        for v in xyz {
            bytes.extend_from_slice(&((v * 65536.0).round() as i32).to_be_bytes());
        }
    }
    bytes
}

const P3: [[f64; 3]; 3] = [
    [0.5151, 0.2412, -0.0011],
    [0.2920, 0.6922, 0.0419],
    [0.1571, 0.0666, 0.7841],
];
const SRGB: [[f64; 3]; 3] = [
    [0.4361, 0.2225, 0.0139],
    [0.3851, 0.7169, 0.0971],
    [0.1431, 0.0606, 0.7141],
];

#[test]
fn reads_display_p3_from_icc_profiles() {
    assert!(icc_is_p3(&icc(P3)));
    assert!(!icc_is_p3(&icc(SRGB)));
    assert!(!icc_is_p3(&icc(P3)[..150]));
    assert!(!icc_is_p3(b""));
}

#[test]
fn turns_display_p3_into_srgb() {
    let convert = |bgra: [u8; 4]| {
        let mut px = bgra;
        p3_to_srgb(&mut px, 1, PixelLayout::Bgra);
        px
    };
    // Pure P3 red, green and blue clip to the sRGB ones; alpha is kept.
    assert_eq!(convert([0, 0, 255, 128]), [0, 0, 255, 128]);
    assert_eq!(convert([0, 255, 0, 255]), [0, 255, 0, 255]);
    assert_eq!(convert([255, 0, 0, 255]), [255, 0, 0, 255]);
    // Greys stay grey, all of them.
    for v in 0..=255 {
        assert_eq!(convert([v, v, v, 255]), [v, v, v, 255]);
    }
    // A muted P3 red is a stronger sRGB red: (200, 100, 50) is about
    // (215, 93, 31) (the exact matrix in floating point).
    let [b, g, r, _] = convert([50, 100, 200, 255]);
    assert!(r.abs_diff(215) <= 1 && g.abs_diff(93) <= 1 && b.abs_diff(31) <= 1);
    // The same in RGBA.
    let mut rgba = [200, 100, 50, 255];
    p3_to_srgb(&mut rgba, 1, PixelLayout::Rgba);
    assert_eq!(rgba, [r, g, b, 255]);

    // Many rows, by bands: every pixel is converted.
    let mut rows = [50, 100, 200, 255].repeat(7 * 40);
    p3_to_srgb(&mut rows, 7, PixelLayout::Bgra);
    assert!(rows.chunks(4).all(|px| px == [b, g, r, 255]));
}

#[test]
fn converts_display_p3_jpegs_to_srgb() {
    let near = |px: [u8; 4], [r, g, b]: [u8; 3]| {
        px[2].abs_diff(r) <= 3 && px[1].abs_diff(g) <= 3 && px[0].abs_diff(b) <= 3
    };
    let pixel = |bytes: Vec<u8>| decode(&bytes, &bgra()).unwrap().pixel(5, 5).unwrap();
    // A muted P3 red is a stronger sRGB red (see `turns_display_p3_into_srgb`).
    let converted = pixel(jpeg([200, 100, 50], Some(icc(P3))));
    assert!(near(converted, [215, 93, 31]), "{converted:?}");
    // Without a profile, or with another one, the pixels are left as they are.
    let plain = pixel(jpeg([200, 100, 50], None));
    assert!(near(plain, [200, 100, 50]), "{plain:?}");
    let other = pixel(jpeg([200, 100, 50], Some(icc(SRGB))));
    assert!(near(other, [200, 100, 50]), "{other:?}");
}

#[cfg(feature = "avif")]
#[test]
fn decodes_avif_photos() {
    let image = decode(RGB_AVIF, &bgra()).unwrap();
    assert_eq!((image.width, image.height), (64, 48));
    assert_eq!(image.pixels.len(), 64 * 48 * 4);

    // Half-transparent red: BGRA order, with its alpha kept.
    let alpha = decode(ALPHA_AVIF, &bgra()).unwrap();
    let px = alpha.pixel(0, 0).unwrap();
    assert!(
        px[2] > 200 && px[1] < 40 && px[0] < 40,
        "red in BGRA: {px:?}"
    );
    assert!((100..=155).contains(&px[3]), "half alpha: {px:?}");
    let rgba = decode(ALPHA_AVIF, &DecodeOptions::default()).unwrap();
    assert_eq!(rgba.pixel(0, 0).unwrap()[0], px[2]);

    assert!(decode(b"\0\0\0\x1cftypavif not really", &bgra()).is_err());
}

#[cfg(feature = "avif")]
#[test]
fn converts_components_to_pixels() {
    let bgra = PixelLayout::Bgra;
    assert_eq!(to_pixels(&[1u8, 2, 3], 3, bgra, |c| c), [3, 2, 1, 255]);
    assert_eq!(to_pixels(&[1u8, 2, 3, 4], 4, bgra, |c| c), [3, 2, 1, 4]);
    assert_eq!(
        to_pixels(&[1u8, 2, 3, 4], 4, PixelLayout::Rgba, |c| c),
        [1, 2, 3, 4]
    );
    assert_eq!(to_pixels(&[9u8], 1, bgra, |c| c), [9, 9, 9, 255]);
    assert_eq!(
        to_pixels(&[0xFF00u16, 0, 0], 3, bgra, |c| (c >> 8) as u8),
        [0, 0, 0xFF, 255]
    );
}

#[test]
fn shrinks_to_cover_a_cell_or_a_box() {
    // The shorter side becomes the cell; the other keeps the ratio, rounded up.
    assert_eq!(cover_size(512, 384, 192), Some((256, 192)));
    assert_eq!(cover_size(384, 512, 192), Some((192, 256)));
    assert_eq!(cover_size(512, 383, 192), Some((257, 192)));
    // Never enlarged.
    assert_eq!(cover_size(512, 384, 384), None);
    assert_eq!(cover_size(512, 384, 1024), None);
    // A sliver keeps at least a pixel.
    assert_eq!(cover_size(5000, 2, 1), Some((2500, 1)));

    // A 2:3 box: a narrower picture binds by its width (cropped at the top and
    // bottom), a wider one by its height (cropped at the sides), never enlarged.
    assert_eq!(cover_box(1000, 1800, 200, 300), Some((200, 360)));
    assert_eq!(cover_box(1280, 1800, 200, 300), Some((214, 300)));
    assert_eq!(cover_box(1280, 900, 200, 300), Some((427, 300)));
    assert_eq!(cover_box(258, 182, 200, 300), None);
    // No height: the width only.
    assert_eq!(cover_box(1280, 900, 200, 0), Some((200, 141)));
}

#[test]
fn scales_huge_photos_down() {
    assert_eq!(fit_within(4000, 3000, MAX_SIDE, MAX_PIXELS), None);
    // Too long a side: 8192 at most.
    assert_eq!(fit_within(20000, 1000, 8192, u64::MAX), Some((8192, 409)));
    // Too many pixels: 32 MP at most, aspect kept.
    let (w, h) = fit_within(8000, 6000, MAX_SIDE, MAX_PIXELS).unwrap();
    assert!(u64::from(w) * u64::from(h) <= MAX_PIXELS);
    assert_eq!((w, h), (6531, 4898));

    let options = DecodeOptions {
        max_side: 50,
        ..bgra()
    };
    let photo = decode(&png(100, 10), &options).unwrap();
    assert_eq!((photo.width, photo.height), (50, 5));
    assert_eq!(decode(&png(100, 10), &bgra()).unwrap().width, 100);
}

#[test]
fn resizes_keeping_the_channels() {
    // Red on the left half, blue on the right, half transparent, in RGBA order.
    let pixels = (0..200 * 100)
        .flat_map(|ix| {
            if ix % 200 < 100 {
                [255, 0, 0, 128]
            } else {
                [0, 0, 255, 128]
            }
        })
        .collect();
    let photo = DecodedPhoto::new(200, 100, PixelLayout::Rgba, pixels).unwrap();
    let half = resize(&photo, 100, 50).unwrap();
    assert_eq!((half.width, half.height), (100, 50));
    assert_eq!(half.pixel(10, 10), Some([255, 0, 0, 128]));
    assert_eq!(half.pixel(90, 40), Some([0, 0, 255, 128]));
    assert_eq!(photo.clone().scale_down(MAX_SIDE, MAX_PIXELS), photo);
    assert_eq!(photo.clone().scale_down(100, MAX_PIXELS).width, 100);
    assert!(DecodedPhoto::new(2, 2, PixelLayout::Rgba, vec![0; 15]).is_none());
}

#[test]
fn encodes_a_jpeg_that_decodes_back() {
    let photo = decode(&png(64, 32), &bgra()).unwrap();
    let bytes = encode_jpeg(&photo, 90).unwrap();
    assert_eq!(sniff_extension(&bytes), "jpg");
    assert_eq!(image_size(&bytes), Some((64, 32)));
    let back = decode(&bytes, &bgra()).unwrap();
    assert_eq!((back.width, back.height), (64, 32));
    let near = |px: [u8; 4], bgra: [u8; 4]| px.iter().zip(bgra).all(|(a, b)| a.abs_diff(b) <= 12);
    // The channels kept in their places: red on the left, blue on the right.
    assert!(near(back.pixel(4, 16).unwrap(), [0, 0, 255, 255]));
    assert!(near(back.pixel(60, 16).unwrap(), [255, 0, 0, 255]));
}

#[test]
fn asks_the_server_to_convert_what_it_cannot_decode() {
    let photo = |mimetype: &str| Media {
        mimetype: mimetype.into(),
        ..Default::default()
    };
    let converted = |mimetype: &str, crypted, decodes_heic| {
        !full_query(&photo(mimetype), crypted, decodes_heic)
            .unsupported_mime
            .is_empty()
    };
    assert!(converted("image/jpeg", false, true));
    assert!(converted("image/x-canon-cr2", false, true));
    // HEIC and HEIF come as they are when decoded here.
    assert!(!converted("image/heic", false, true));
    assert!(!converted("image/HEIF-sequence", false, true));
    assert!(converted("image/heic", false, false));
    // AVIF as the build decodes it.
    assert_eq!(
        converted("image/avif", false, true),
        !cfg!(feature = "avif")
    );
    // The server cannot convert an encrypted library's.
    assert!(!converted("image/x-canon-cr2", true, false));
    assert_eq!(
        full_query(&photo("image/png"), false, false).unsupported_mime,
        ["all"]
    );
}
