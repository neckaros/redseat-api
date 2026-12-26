//! Letters: measured and drawn with the system's fonts (cosmic-text), whatever the
//! script, emojis in their colours.

use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use cosmic_text::{
    Attrs, Buffer, CacheKey, Family, FontSystem, Metrics, Shaping, Style, SwashCache, SwashContent,
    SwashImage, Weight,
};

use super::geometry::Rect;
use super::layers::{Align, Color, Text};
use super::raster::{Sprite, blur_plane, quads, quads_mut};

/// From one line to the next, and around the letters, in their height.
const LINE: f32 = 1.2;
const PAD_X: f32 = 0.35;
const PAD_Y: f32 = 0.12;
/// Room for the shadow around the box.
const MARGIN: f32 = 0.25;
/// The size texts are measured at: their widths grow with their size.
const MEASURED_AT: f32 = 100.;
/// The highest letters drawn; bigger ones are these scaled up.
const HIGHEST: f32 = 1500.;
/// The most pixels a text is drawn in: a long one with big letters is mostly out of the
/// photo, and is these scaled up.
const MOST_PIXELS: f32 = 48_000_000.;

struct Fonts {
    system: FontSystem,
    cache: SwashCache,
    families: Vec<String>,
}

static FONTS: LazyLock<Mutex<Fonts>> = LazyLock::new(|| {
    let mut system = font_system();
    let mut families: Vec<String> = (system.db().faces())
        .filter_map(|face| Some(face.families.first()?.0.clone()))
        // The ones a system keeps for itself, and Windows' vertical ones.
        .filter(|name| !name.starts_with(['.', '@']))
        .collect();
    families.sort_by_key(|name| name.to_lowercase());
    families.dedup();
    let sans = [
        "Segoe UI",
        "Helvetica Neue",
        "Noto Sans",
        "Roboto",
        "Open Sans",
        "DejaVu Sans",
        "Liberation Sans",
        "Arial",
    ];
    let found = (sans.into_iter()).find(|name| families.iter().any(|family| family == name));
    if let Some(name) = found.or(families.first().map(String::as_str)) {
        system.db_mut().set_sans_serif_family(name);
    }
    Mutex::new(Fonts {
        system,
        cache: SwashCache::new(),
        families,
    })
});

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn font_system() -> FontSystem {
    FontSystem::new()
}

/// A phone's fonts, whose folder cosmic-text does not know.
#[cfg(any(target_os = "ios", target_os = "android"))]
fn font_system() -> FontSystem {
    let folder = if cfg!(target_os = "android") {
        "/system/fonts".to_owned()
    } else {
        // The simulator's own, not its Mac's.
        let root = std::env::var("SIMULATOR_ROOT").unwrap_or_default();
        format!("{root}/System/Library/Fonts")
    };
    let mut fonts = cosmic_text::fontdb::Database::new();
    fonts.load_fonts_dir(folder);
    FontSystem::new_with_locale_and_db("en-US".to_owned(), fonts)
}

fn fonts() -> MutexGuard<'static, Fonts> {
    FONTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The system's font families, by name. The first call reads them all (up to a second):
/// make it on a background thread before the first text.
pub fn font_families() -> Vec<String> {
    fonts().families.clone()
}

/// `text` laid out with letters `size` high; `None` without a font.
fn layout(fonts: &mut Fonts, text: &Text, size: f32) -> Option<Buffer> {
    if fonts.system.db().is_empty() {
        return None;
    }
    let family = match &text.font {
        Some(name) if fonts.families.contains(name) => Family::Name(name),
        _ => Family::SansSerif,
    };
    let weight = if text.bold {
        Weight::BOLD
    } else {
        Weight::NORMAL
    };
    let style = if text.italic {
        Style::Italic
    } else {
        Style::Normal
    };
    let attrs = Attrs::new().family(family).weight(weight).style(style);
    let mut buffer = Buffer::new(&mut fonts.system, Metrics::new(size, size * LINE));
    buffer.set_size(None, None);
    buffer.set_text(&text.text, &attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(&mut fonts.system, false);
    Some(buffer)
}

/// The width of the widest line and how many there are.
fn extent(buffer: &Buffer) -> (f32, usize) {
    (buffer.layout_runs()).fold((0., 0), |(width, lines), run| {
        (f32::max(width, run.line_w), lines + 1)
    })
}

/// The box `text` takes, its padding included.
pub(super) fn measure(text: &Text) -> (f32, f32) {
    let (width, lines) = match layout(&mut fonts(), text, MEASURED_AT) {
        Some(buffer) => extent(&buffer),
        None => (0., text.text.lines().count()),
    };
    (
        // An empty text still has a box to see.
        (width / MEASURED_AT).max(0.5) * text.size + PAD_X * 2. * text.size,
        (lines.max(1) as f32 * LINE + PAD_Y * 2.) * text.size,
    )
}

/// A letter: the system's own drawing of one cosmic-text cannot read, on Apple's.
fn drawn(system: &mut FontSystem, cache: &mut SwashCache, key: CacheKey) -> Option<SwashImage> {
    let image = cache.get_image_uncached(system, key);
    #[cfg(target_vendor = "apple")]
    // An emoji of iOS is read as an outline with nothing in it.
    if (image.as_ref()).is_none_or(|image| image.data.iter().all(|value| *value == 0)) {
        let size = f32::from_bits(key.font_size_bits);
        return super::apple::glyph(system, key.font_id, key.glyph_id, size);
    }
    image
}

/// `text` drawn with `scale` pixels per pixel of its layer, and the part of its layer
/// the image fills: its box and some room for the shadow.
pub(super) fn sprite(text: &Text, scale: f32) -> (Sprite, Rect) {
    let margin = MARGIN * text.size;
    let within = Rect::centered(text.box_size.0, text.box_size.1).grown(margin);
    let most = (MOST_PIXELS / (within.width * within.height).max(1e-3)).sqrt();
    let size = (text.size * scale.min(most)).clamp(1., HIGHEST);
    let scale = size / text.size.max(1e-3);
    let width = (within.width * scale).ceil().max(1.) as usize;
    let height = (within.height * scale).ceil().max(1.) as usize;
    let mut out = Sprite {
        width: width as u32,
        height: height as u32,
        pixels: vec![0; width * height * 4],
    };
    let margin = margin * scale;
    if let Some(color) = text.background {
        let boxed = Rect::new(0., 0., width as f32, height as f32).grown(-margin);
        fill_box(&mut out, boxed, size * 0.2, color);
    }

    let mut fonts = fonts();
    let Some(buffer) = layout(&mut fonts, text, size) else {
        return (out, within);
    };
    // The letters on their own, over nothing, for their shadow.
    let mut letters = Sprite {
        pixels: vec![0; out.pixels.len()],
        ..out
    };
    let (widest, _) = extent(&buffer);
    let left = margin + PAD_X * size;
    let top = margin + PAD_Y * size;
    let Fonts { system, cache, .. } = &mut *fonts;
    for run in buffer.layout_runs() {
        let shift = match text.align {
            Align::Left => 0.,
            Align::Center => (widest - run.line_w) / 2.,
            Align::Right => widest - run.line_w,
        };
        for glyph in run.glyphs {
            let placed = glyph.physical((left + shift, top + run.line_y), 1.);
            let Some(image) = drawn(system, cache, placed.cache_key) else {
                continue;
            };
            let x = placed.x + image.placement.left;
            let y = placed.y - image.placement.top;
            let columns = image.placement.width as usize;
            let step = match image.content {
                SwashContent::Mask => 1,
                SwashContent::Color | SwashContent::SubpixelMask => 4,
            };
            for (at, value) in image.data.chunks_exact(step).enumerate() {
                let (px, py) = (
                    x + (at % columns.max(1)) as i32,
                    y + (at / columns.max(1)) as i32,
                );
                let color = match value {
                    [alpha] => scaled(text.color, *alpha),
                    [r, g, b, a] => Color {
                        r: *r,
                        g: *g,
                        b: *b,
                        a: *a,
                    },
                    _ => continue,
                };
                over(&mut letters, px, py, color);
            }
        }
    }
    drop(fonts);

    if text.shadow {
        let alpha: Vec<f32> = (quads(&letters.pixels))
            .map(|pixel| pixel.last().copied().map_or(0., f32::from))
            .collect();
        let down = (size * 0.03).round() as usize;
        let shade = blur_plane(&alpha, width, height, size * 0.05);
        for (at, value) in shade.iter().enumerate() {
            let alpha = (value * 0.6) as u8;
            if alpha > 0 {
                let (x, y) = (at % width, at / width + down);
                over(&mut out, x as i32, y as i32, scaled(Color::BLACK, alpha));
            }
        }
    }
    for (under, letter) in (quads_mut(&mut out.pixels)).zip(quads(&letters.pixels)) {
        if let Some(alpha) = letter.last().filter(|alpha| **alpha > 0) {
            let left = 255 - u32::from(*alpha);
            for (c, over) in under.iter_mut().zip(letter) {
                *c = (u32::from(*over) + (u32::from(*c) * left + 127) / 255).min(255) as u8;
            }
        }
    }
    (out, within)
}

/// `color`, its alpha times `by`.
fn scaled(color: Color, by: u8) -> Color {
    Color {
        a: ((u32::from(color.a) * u32::from(by) + 127) / 255) as u8,
        ..color
    }
}

/// Lays `color` over the pixel at `x`, `y`.
fn over(sprite: &mut Sprite, x: i32, y: i32, color: Color) {
    if x < 0 || y < 0 || x >= sprite.width as i32 || y >= sprite.height as i32 {
        return;
    }
    let at = (y as usize * sprite.width as usize + x as usize) * 4;
    let alpha = u32::from(color.a);
    if let Some(pixel) = sprite.pixels.get_mut(at..at + 4) {
        for (c, over) in pixel.iter_mut().zip([color.r, color.g, color.b, 255]) {
            *c = ((u32::from(over) * alpha + u32::from(*c) * (255 - alpha) + 127) / 255) as u8;
        }
    }
}

/// `boxed` filled with `color`, its corners `round`.
fn fill_box(sprite: &mut Sprite, boxed: Rect, round: f32, color: Color) {
    let center = boxed.center();
    let (hw, hh) = (boxed.width / 2. - round, boxed.height / 2. - round);
    for y in 0..sprite.height as i32 {
        for x in 0..sprite.width as i32 {
            let dx = ((x as f32 + 0.5 - center.x).abs() - hw).max(0.);
            let dy = ((y as f32 + 0.5 - center.y).abs() - hh).max(0.);
            let covered = (round - dx.hypot(dy) + 0.5).clamp(0., 1.);
            if covered > 0. {
                over(sprite, x, y, scaled(color, (covered * 255.) as u8));
            }
        }
    }
}

#[cfg(all(test, target_vendor = "apple"))]
mod tests {
    use super::*;

    /// On a Mac cosmic-text reads the emojis too: the system draws the same at the same place.
    #[test]
    fn the_system_draws_an_emoji_as_it_is_read() {
        // Measured with the fonts: before they are held.
        let text = Text::new("\u{1f377}", 100.);
        let mut fonts = fonts();
        let buffer = layout(&mut fonts, &text, 100.).unwrap();
        let run = buffer.layout_runs().next().unwrap();
        let key = run.glyphs[0].physical((0., 0.), 1.).cache_key;
        let Fonts { system, cache, .. } = &mut *fonts;
        let read = cache.get_image_uncached(system, key).unwrap();
        let drawn = super::super::apple::glyph(system, key.font_id, key.glyph_id, 100.).unwrap();
        // The middle of each, and its mean colour where it is opaque.
        let seen = |image: &SwashImage| {
            let place = image.placement;
            let mut sums = [0_f32; 4];
            for pixel in image.data.chunks_exact(4).filter(|pixel| pixel[3] > 200) {
                for (sum, c) in sums.iter_mut().zip(pixel) {
                    *sum += f32::from(*c);
                }
            }
            let opaque = sums[3] / 255.;
            [
                place.left as f32 + place.width as f32 / 2.,
                place.top as f32 - place.height as f32 / 2.,
                opaque.sqrt(),
                sums[0] / opaque,
                sums[1] / opaque,
                sums[2] / opaque,
            ]
        };
        let (read, drawn) = (seen(&read), seen(&drawn));
        for (one, other) in read.iter().zip(&drawn) {
            assert!((one - other).abs() < 8., "{read:?} {drawn:?}");
        }
    }
}
