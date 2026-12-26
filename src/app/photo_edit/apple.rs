//! The letters only the system can read: the emojis of iOS are images in a format of
//! Apple's own.

use std::ptr::{NonNull, null, null_mut};

use cosmic_text::fontdb::ID;
use cosmic_text::{FontSystem, SwashContent, SwashImage};
use objc2_core_foundation::{CFString, CGPoint, CGRect};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGImageAlphaInfo, kCGColorSpaceSRGB,
};
use objc2_core_text::{CTFont, CTFontOrientation};

/// The widest letter drawn, in pixels.
const WIDEST: f64 = 8192.;

/// A letter in its colours, `size` pixels high; `None` when it shows nothing.
pub(super) fn glyph(fonts: &FontSystem, font: ID, glyph: u16, size: f32) -> Option<SwashImage> {
    let name = CFString::from_str(&fonts.db().face(font)?.post_script_name);
    // SAFETY: a null matrix is none.
    let font = unsafe { CTFont::with_name(&name, f64::from(size), null()) };
    let glyph = NonNull::from(&glyph);
    // SAFETY: one glyph is given and counted, and null asks for no rectangle of each.
    let bounds: CGRect = unsafe {
        font.bounding_rects_for_glyphs(CTFontOrientation::Horizontal, glyph, null_mut(), 1)
    };
    // From the letter's origin, up.
    let (left, bottom) = (bounds.origin.x.floor(), bounds.origin.y.floor());
    let width = (bounds.origin.x + bounds.size.width).ceil() - left;
    let height = (bounds.origin.y + bounds.size.height).ceil() - bottom;
    if !(1. ..=WIDEST).contains(&width) || !(1. ..=WIDEST).contains(&height) {
        return None;
    }
    let (columns, rows) = (width as usize, height as usize);
    let mut data = vec![0_u8; columns * rows * 4];
    // SAFETY: a constant of the system.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    // SAFETY: `data` has `rows` rows of `columns` pixels of four bytes, and outlives the
    // context, dropped before it is read.
    let context = unsafe {
        CGBitmapContextCreate(
            data.as_mut_ptr().cast(),
            columns,
            rows,
            8,
            columns * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    let origin = CGPoint {
        x: -left,
        y: -bottom,
    };
    // SAFETY: one glyph and its position are given and counted.
    unsafe { font.draw_glyphs(glyph, NonNull::from(&origin), 1, &context) };
    drop(context);
    for pixel in data.chunks_exact_mut(4) {
        if let [r, g, b, a @ 1..=254] = pixel {
            let alpha = u32::from(*a);
            for c in [r, g, b] {
                *c = ((u32::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    let mut image = SwashImage::new();
    image.content = SwashContent::Color;
    image.placement.left = left as i32;
    image.placement.top = (bottom + height) as i32;
    image.placement.width = columns as u32;
    image.placement.height = rows as u32;
    image.data = data;
    Some(image)
}
