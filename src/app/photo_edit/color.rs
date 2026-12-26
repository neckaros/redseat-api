//! The light and colours of a photo: its adjustments, looks, and what they do to pixels.
//!
//! Everything that only looks at a pixel's own colour is baked in one table ([`Lut`])
//! read once per pixel; clarity, sharpness, vignette and grain look around it and
//! come after.

use rayon::prelude::*;

use super::geometry::{Point, Rect};
use super::raster::{Canvas, blur_plane, quads, quads_mut};

/// A slider of the photo's light, colour or detail. Its value goes from
/// [`Adjustment::least`] to 100, 0 changing nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Adjustment {
    Exposure,
    Contrast,
    Highlights,
    Shadows,
    Whites,
    Blacks,
    Temperature,
    Tint,
    Saturation,
    Vibrance,
    Clarity,
    Sharpness,
    Vignette,
    Grain,
}

/// The adjustments shown together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum AdjustmentGroup {
    Light,
    Color,
    Detail,
}

impl AdjustmentGroup {
    pub const ALL: [AdjustmentGroup; 3] = [
        AdjustmentGroup::Light,
        AdjustmentGroup::Color,
        AdjustmentGroup::Detail,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AdjustmentGroup::Light => "Light",
            AdjustmentGroup::Color => "Color",
            AdjustmentGroup::Detail => "Detail",
        }
    }

    pub fn adjustments(self) -> &'static [Adjustment] {
        use Adjustment::*;
        match self {
            AdjustmentGroup::Light => &[Exposure, Contrast, Highlights, Shadows, Whites, Blacks],
            AdjustmentGroup::Color => &[Temperature, Tint, Saturation, Vibrance],
            AdjustmentGroup::Detail => &[Clarity, Sharpness, Vignette, Grain],
        }
    }
}

impl Adjustment {
    pub fn label(self) -> &'static str {
        match self {
            Adjustment::Exposure => "Exposure",
            Adjustment::Contrast => "Contrast",
            Adjustment::Highlights => "Highlights",
            Adjustment::Shadows => "Shadows",
            Adjustment::Whites => "Whites",
            Adjustment::Blacks => "Blacks",
            Adjustment::Temperature => "Temperature",
            Adjustment::Tint => "Tint",
            Adjustment::Saturation => "Saturation",
            Adjustment::Vibrance => "Vibrance",
            Adjustment::Clarity => "Clarity",
            Adjustment::Sharpness => "Sharpness",
            Adjustment::Vignette => "Vignette",
            Adjustment::Grain => "Grain",
        }
    }

    /// The lowest value: 0 for what can only be added, else -100.
    pub fn least(self) -> f32 {
        match self {
            Adjustment::Sharpness | Adjustment::Grain => 0.,
            _ => -100.,
        }
    }
}

const COUNT: usize = Adjustment::Grain as usize + 1;

/// The value of every adjustment.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Adjustments([f32; COUNT]);

impl Adjustments {
    pub fn get(&self, adjustment: Adjustment) -> f32 {
        self.0.get(adjustment as usize).copied().unwrap_or(0.)
    }

    /// Set within its bounds.
    pub fn set(&mut self, adjustment: Adjustment, value: f32) {
        if let Some(slot) = self.0.get_mut(adjustment as usize)
            && value.is_finite()
        {
            *slot = value.clamp(adjustment.least(), 100.);
        }
    }

    pub fn is_neutral(&self) -> bool {
        self.0.iter().all(|value| *value == 0.)
    }

    /// From -1 (or 0) to 1.
    fn part(&self, adjustment: Adjustment) -> f32 {
        self.get(adjustment) / 100.
    }

    /// The light a photo lacks, from how its pixels spread: its darkest and lightest
    /// ones brought near black and white, its middle tones nearer to the middle, and a
    /// little more colour. The adjustments it does not know are left at 0.
    pub(super) fn auto(canvas: &Canvas) -> Adjustments {
        let mut counts = [0u32; 256];
        // Some 250 000 pixels tell enough.
        let step = (canvas.pixels.len() / 4 / 250_000).max(1);
        for pixel in quads(&canvas.pixels).step_by(step) {
            let [r, g, b, _] = pixel;
            let light = luma([f32::from(*r), f32::from(*g), f32::from(*b)]);
            if let Some(count) = counts.get_mut(light.round() as usize) {
                *count += 1;
            }
        }
        let total: u32 = counts.iter().sum();
        let at = |share: f32| {
            let target = (total as f32 * share) as u32;
            let mut seen = 0;
            let found = counts.iter().position(|count| {
                seen += count;
                seen > target
            });
            found.unwrap_or(0) as f32 / 255.
        };
        let (dark, middle, light) = (at(0.005), at(0.5), at(0.995));
        let mut found = Adjustments::default();
        // One flat colour has no light to spread.
        if total == 0 || light - dark < 0.02 {
            return found;
        }
        // Up to twice as bright: the middle to the middle, as far as the lights allow.
        let brighter = |from: f32, to: f32| (linear(to) / linear(from.max(0.02))).log2();
        let gain = brighter(middle, 0.46) * 0.5 + brighter(light, 0.9).max(0.) * 0.3;
        let gain = gain.clamp(-0.6, 0.8);
        found.set(Adjustment::Exposure, gain * 50.);
        let after = |tone: f32| gamma(linear(tone) * gain.exp2()).min(1.);
        let (dark, light) = (after(dark), after(light));
        found.set(
            Adjustment::Contrast,
            ((0.8 - (light - dark)) * 60.).clamp(0., 25.),
        );
        let whites = (0.98 - light) / (WHITES * light.powi(4)).max(0.05);
        found.set(Adjustment::Whites, (whites * 100.).clamp(0., 60.));
        let blacks = (0.02 - dark) / (BLACKS * (1. - dark).powi(4)).max(0.02);
        found.set(Adjustment::Blacks, (blacks * 100.).clamp(-70., 0.));
        found.set(Adjustment::Vibrance, 12.);
        for value in &mut found.0 {
            *value = value.round();
        }
        found
    }
}

/// A ready-made mood.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Look {
    Vivid,
    Golden,
    Cool,
    Fade,
    Film,
    Vintage,
    Mono,
    Noir,
    Sepia,
}

/// What a look does, each part from none (0) up.
struct Mood {
    contrast: f32,
    /// Blacks lifted, whites lowered.
    fade: f32,
    saturation: f32,
    warmth: f32,
    /// Added to the dark and to the light tones.
    shadows: [f32; 3],
    highlights: [f32; 3],
}

impl Look {
    pub const ALL: [Look; 9] = [
        Look::Vivid,
        Look::Golden,
        Look::Cool,
        Look::Fade,
        Look::Film,
        Look::Vintage,
        Look::Mono,
        Look::Noir,
        Look::Sepia,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Look::Vivid => "Vivid",
            Look::Golden => "Golden",
            Look::Cool => "Cool",
            Look::Fade => "Fade",
            Look::Film => "Film",
            Look::Vintage => "Vintage",
            Look::Mono => "Mono",
            Look::Noir => "Noir",
            Look::Sepia => "Sepia",
        }
    }

    fn mood(self) -> Mood {
        let none = Mood {
            contrast: 0.,
            fade: 0.,
            saturation: 0.,
            warmth: 0.,
            shadows: [0.; 3],
            highlights: [0.; 3],
        };
        match self {
            Look::Vivid => Mood {
                contrast: 0.25,
                saturation: 0.35,
                ..none
            },
            Look::Golden => Mood {
                contrast: 0.1,
                saturation: 0.1,
                warmth: 0.2,
                highlights: [0.04, 0.02, -0.03],
                ..none
            },
            Look::Cool => Mood {
                contrast: 0.12,
                saturation: -0.08,
                warmth: -0.2,
                shadows: [-0.02, 0., 0.04],
                ..none
            },
            Look::Fade => Mood {
                fade: 0.12,
                saturation: -0.2,
                ..none
            },
            Look::Film => Mood {
                contrast: 0.18,
                fade: 0.05,
                saturation: -0.08,
                shadows: [-0.03, 0.01, 0.04],
                highlights: [0.05, 0.02, -0.04],
                ..none
            },
            Look::Vintage => Mood {
                fade: 0.09,
                saturation: -0.3,
                warmth: 0.15,
                shadows: [0.05, 0., 0.03],
                highlights: [0.03, 0.02, -0.06],
                ..none
            },
            Look::Mono => Mood {
                contrast: 0.1,
                saturation: -1.,
                ..none
            },
            Look::Noir => Mood {
                contrast: 0.6,
                saturation: -1.,
                shadows: [-0.04; 3],
                ..none
            },
            Look::Sepia => Mood {
                contrast: 0.05,
                fade: 0.03,
                saturation: -1.,
                shadows: [0.06, 0.02, -0.05],
                highlights: [0.05, 0.01, -0.09],
                ..none
            },
        }
    }

    fn apply(self, rgb: [f32; 3]) -> [f32; 3] {
        let mood = self.mood();
        let warmed = warm(rgb, mood.warmth, 0.);
        let mut out = saturate(warmed.map(|c| contrast(c, mood.contrast)), mood.saturation);
        let light = luma(out).clamp(0., 1.);
        for ((c, dark), bright) in out.iter_mut().zip(mood.shadows).zip(mood.highlights) {
            *c += dark * (1. - light) + bright * light;
            *c = mood.fade + *c * (1. - mood.fade * 1.6);
        }
        out
    }
}

/// How much whites and blacks at 100 move a pure white or black.
const WHITES: f32 = 0.25;
const BLACKS: f32 = 0.2;

pub(super) fn luma([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn gamma(c: f32) -> f32 {
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1. / 2.4) - 0.055
    }
}

/// Warmer (or cooler) and pinker (or greener), as light as before.
fn warm(rgb: [f32; 3], temperature: f32, tint: f32) -> [f32; 3] {
    if temperature == 0. && tint == 0. {
        return rgb;
    }
    let gains = [
        (temperature * 0.8 + tint * 0.15).exp2(),
        (-tint * 0.4).exp2(),
        (-temperature * 0.9 + tint * 0.15).exp2(),
    ];
    let light = luma(gains);
    let mut out = rgb;
    for (c, gain) in out.iter_mut().zip(gains) {
        *c = gamma(linear(*c) * gain / light);
    }
    out
}

/// `c` further from the middle grey (or nearer to it), black and white staying.
fn contrast(c: f32, amount: f32) -> f32 {
    if amount > 0. {
        let steep = amount * 4.;
        0.5 + (steep * (c - 0.5)).tanh() / (2. * (steep / 2.).tanh())
    } else {
        0.5 + (c - 0.5) * (1. + amount * 0.7)
    }
}

fn saturate(rgb: [f32; 3], amount: f32) -> [f32; 3] {
    let light = luma(rgb);
    rgb.map(|c| light + (c - light) * (1. + amount))
}

/// `rgb` (0 to 1) through the adjustments that only look at a pixel's own colour.
fn adjust(rgb: [f32; 3], adjustments: &Adjustments) -> [f32; 3] {
    let part = |adjustment| adjustments.part(adjustment);
    let mut out = warm(rgb, part(Adjustment::Temperature), part(Adjustment::Tint));
    let exposure = part(Adjustment::Exposure);
    if exposure != 0. {
        let gain = (exposure * 2.).exp2();
        // Brightened, the lightest tones are held back rather than cut at once.
        let hold = (gain - 1.).max(0.) * 0.5;
        out = out.map(|c| {
            let c = linear(c);
            gamma(c * gain / (1. + c * hold))
        });
    }
    let light = luma(out).clamp(0., 1.);
    let dark = 1. - light;
    let shift = part(Adjustment::Shadows) * 2.2 * light * dark.powi(3)
        + part(Adjustment::Highlights) * 2.2 * light.powi(3) * dark
        + part(Adjustment::Whites) * WHITES * light.powi(4)
        + part(Adjustment::Blacks) * BLACKS * dark.powi(4);
    if shift != 0. {
        // Half added, half scaled: colours stay as strong as the tone moves.
        out = out.map(|c| c + shift * (0.5 + 0.5 * c / light.max(0.02)));
    }
    let amount = part(Adjustment::Contrast);
    if amount != 0. {
        out = out.map(|c| contrast(c, amount));
    }
    let vibrance = part(Adjustment::Vibrance);
    if vibrance != 0. {
        let most = out.into_iter().fold(0., f32::max);
        let least = out.into_iter().fold(1., f32::min);
        let strength = (most - least).clamp(0., 1.);
        out = saturate(out, vibrance * (1. - strength));
    }
    saturate(out, part(Adjustment::Saturation))
}

/// Points per side of the table.
const SIDE: usize = 33;

/// Every colour's result, on a 33³ grid read between its points.
pub(super) struct Lut(Vec<[f32; 3]>);

impl Lut {
    /// `None` when nothing it holds changes a colour.
    pub(super) fn new(adjustments: &Adjustments, look: Option<(Look, f32)>) -> Option<Lut> {
        let look = look.filter(|(_, strength)| *strength > 0.);
        let around = [
            Adjustment::Clarity,
            Adjustment::Sharpness,
            Adjustment::Vignette,
            Adjustment::Grain,
        ];
        let mut own = *adjustments;
        for adjustment in around {
            own.set(adjustment, 0.);
        }
        if own.is_neutral() && look.is_none() {
            return None;
        }
        let of = |at: usize| at as f32 / (SIDE - 1) as f32;
        let table = (0..SIDE * SIDE * SIDE).into_par_iter().map(|at| {
            let rgb = [of(at % SIDE), of(at / SIDE % SIDE), of(at / SIDE / SIDE)];
            let mut out = adjust(rgb, &own);
            if let Some((look, strength)) = look {
                let changed = look.apply(out.map(|c| c.clamp(0., 1.)));
                for (c, changed) in out.iter_mut().zip(changed) {
                    *c += (changed - *c) * strength.min(1.);
                }
            }
            out.map(|c| c.clamp(0., 1.) * 255.)
        });
        Some(Lut(table.collect()))
    }

    fn point(&self, r: usize, g: usize, b: usize) -> [f32; 3] {
        let at = r + SIDE * (g + SIDE * b);
        self.0.get(at).copied().unwrap_or([0.; 3])
    }

    /// A colour (0 to 255) through the table, between the four points around it.
    fn read(&self, rgb: [u8; 3]) -> [f32; 3] {
        let [r, g, b] = rgb.map(|c| f32::from(c) * (SIDE - 1) as f32 / 255.);
        let cell = |c: f32| (c as usize).min(SIDE - 2);
        let (ri, gi, bi) = (cell(r), cell(g), cell(b));
        let (rf, gf, bf) = (r - ri as f32, g - gi as f32, b - bi as f32);
        // From the darkest corner to the lightest, by the strongest channel first.
        let mut order = [(rf, [1, 0, 0]), (gf, [0, 1, 0]), (bf, [0, 0, 1])];
        order.sort_by(|(a, _), (b, _)| b.total_cmp(a));
        let [(first, a), (second, c), (third, _)] = order;
        let steps = [
            (1. - first, [0, 0, 0]),
            (first - second, a),
            (second - third, [a[0] + c[0], a[1] + c[1], a[2] + c[2]]),
            (third, [1, 1, 1]),
        ];
        let mut out = [0.; 3];
        for (weight, [dr, dg, db]) in steps {
            let point = self.point(ri + dr, gi + dg, bi + db);
            for (sum, value) in out.iter_mut().zip(point) {
                *sum += value * weight;
            }
        }
        out
    }

    pub(super) fn apply(&self, canvas: &mut Canvas) {
        canvas.pixels.par_chunks_mut(4 * 4096).for_each(|chunk| {
            // Neighbours often have the same colour.
            let mut last = ([0u8; 3], self.read([0; 3]).map(|c| c.round() as u8));
            for pixel in quads_mut(chunk) {
                let [r, g, b, _] = pixel;
                let rgb = [*r, *g, *b];
                if rgb != last.0 {
                    last = (rgb, self.read(rgb).map(|c| c.round() as u8));
                }
                [*r, *g, *b] = last.1;
            }
        });
    }
}

/// Clarity and sharpness, on a canvas of `scale` pixels per pixel of the frame whose
/// long side is `long`.
pub(super) fn detail(canvas: &mut Canvas, adjustments: &Adjustments, scale: f32, long: f32) {
    let clarity = adjustments.part(Adjustment::Clarity);
    let sharpness = adjustments.part(Adjustment::Sharpness);
    if clarity == 0. && sharpness == 0. {
        return;
    }
    let (width, height) = (canvas.width as usize, canvas.height as usize);
    let light: Vec<f32> = (canvas.pixels.par_chunks_exact(4))
        .map(|pixel| match pixel {
            [r, g, b, _] => luma([f32::from(*r), f32::from(*g), f32::from(*b)]),
            _ => 0.,
        })
        .collect();
    let mut change = vec![0f32; light.len()];
    if clarity != 0. {
        let wide = blur_plane(&light, width, height, long * scale * 0.012);
        (change.par_iter_mut().zip(&light).zip(&wide)).for_each(|((change, light), wide)| {
            // The middle tones only: neither halos on whites nor crushed blacks.
            let middle = 1. - (light / 127.5 - 1.).powi(2);
            *change += (light - wide) * clarity * 0.8 * middle;
        });
    }
    if sharpness != 0. {
        let near = blur_plane(&light, width, height, (long * scale * 0.0004).max(0.8));
        (change.par_iter_mut().zip(&light).zip(&near)).for_each(|((change, light), near)| {
            *change += ((light - near) * sharpness * 1.8).clamp(-60., 60.);
        });
    }
    (canvas.pixels.par_chunks_exact_mut(4).zip(&change)).for_each(|(pixel, change)| {
        for c in pixel.iter_mut().take(3) {
            *c = (f32::from(*c) + change).round() as u8;
        }
    });
}

/// Vignette around `crop`'s middle and grain, on a canvas whose top left is at `origin`
/// of the frame with `scale` pixels per pixel of it. The grain's size follows `unit`
/// and stays where it is as the scale changes.
pub(super) fn finish(
    canvas: &mut Canvas,
    adjustments: &Adjustments,
    crop: Rect,
    origin: Point,
    scale: f32,
    unit: f32,
) {
    let vignette = adjustments.part(Adjustment::Vignette);
    let grain = adjustments.part(Adjustment::Grain);
    if vignette == 0. && grain == 0. {
        return;
    }
    let center = crop.center();
    let half = (crop.width.max(1.) / 2., crop.height.max(1.) / 2.);
    // At least a pixel of the canvas, or it would shimmer away when scaled down.
    let speck = (unit * 0.7).max(1. / scale);
    canvas.rows().for_each(|(y, row)| {
        let fy = origin.y + (y as f32 + 0.5) / scale;
        for (x, pixel) in quads_mut(row).enumerate() {
            let fx = origin.x + (x as f32 + 0.5) / scale;
            let mut gain = 1.;
            if vignette != 0. {
                let far = ((fx - center.x) / half.0).hypot((fy - center.y) / half.1);
                let edge = ((far - 0.5) / 0.9).clamp(0., 1.);
                let edge = edge * edge * (3. - 2. * edge);
                gain = 1. - vignette * 0.85 * edge;
            }
            let mut noise = 0.;
            if grain != 0. {
                let [r, g, b, _] = *pixel;
                let light = luma([r, g, b].map(f32::from));
                let middle = 1. - (light / 127.5 - 1.).powi(2) * 0.7;
                noise = grain * 42. * middle * speckle((fx / speck) as i32, (fy / speck) as i32);
            }
            for c in pixel.iter_mut().take(3) {
                let value = f32::from(*c);
                let value = match gain > 1. {
                    // A light vignette goes to white.
                    true => value + (255. - value) * (gain - 1.),
                    false => value * gain,
                };
                *c = (value + noise).round() as u8;
            }
        }
    });
}

/// The same noise for the same cell, around 0, mostly between -1 and 1.
fn speckle(x: i32, y: i32) -> f32 {
    let mut hash = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
    hash = (hash ^ (hash >> 15)).wrapping_mul(0x2C1B_3C6D);
    hash = (hash ^ (hash >> 12)).wrapping_mul(0x297A_2D39);
    hash ^= hash >> 15;
    let (a, b) = (hash & 0xFFFF, hash >> 16);
    // Two throws: near the middle more often than far from it.
    (a as f32 + b as f32) / 65535. - 1.
}
