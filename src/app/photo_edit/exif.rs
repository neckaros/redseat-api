//! The infos written in an edited photo: a new, small EXIF block. The original's is never
//! copied: the thumbnail and the maker's notes it may hold show the photo as it was,
//! faces hidden by an edit included.

use time::{OffsetDateTime, UtcOffset};

use crate::app::photos::DecodedPhoto;
use crate::types::media::Media;

/// What an edited photo keeps of its original.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PhotoInfos {
    /// When it was taken, in Unix milliseconds, and the time zone to write it in
    /// (seconds east of UTC).
    pub taken: Option<i64>,
    pub utc_offset: i32,
    /// In degrees.
    pub position: Option<(f64, f64)>,
    /// The camera's make and model.
    pub camera: Option<String>,
    /// In seconds, as `1/250` or `2`.
    pub exposure: Option<String>,
    pub f_number: Option<f64>,
    pub iso: Option<u64>,
    /// In millimeters.
    pub focal: Option<u64>,
}

impl PhotoInfos {
    /// Those of `media`, its date in a time zone `utc_offset` seconds east of UTC.
    pub fn of(media: &Media, utc_offset: i32) -> Self {
        PhotoInfos {
            taken: media.created,
            utc_offset,
            position: media.lat.zip(media.long),
            camera: media.model.clone(),
            exposure: media.sspeed.clone(),
            f_number: media.f_number,
            iso: media.iso,
            focal: media.focal,
        }
    }

    /// As a TIFF block, what a JPEG's EXIF segment holds.
    pub(super) fn exif(&self) -> Vec<u8> {
        let date = self.taken.and_then(|ms| {
            let offset = UtcOffset::from_whole_seconds(self.utc_offset).unwrap_or(UtcOffset::UTC);
            let at = OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000)).ok()?;
            // A year is written in four digits.
            (at.checked_to_offset(offset)).filter(|at| (0..=9999).contains(&at.year()))
        });
        let written = date.map(|at| {
            format!(
                "{:04}:{:02}:{:02} {:02}:{:02}:{:02}",
                at.year(),
                u8::from(at.month()),
                at.day(),
                at.hour(),
                at.minute(),
                at.second()
            )
        });
        let zone = date.map(|at| {
            let (hours, minutes, _) = at.offset().as_hms();
            let sign = if hours < 0 || minutes < 0 { '-' } else { '+' };
            format!("{sign}{:02}:{:02}", hours.abs(), minutes.abs())
        });

        let mut photo = Vec::new();
        let exposure = self.exposure.as_deref().and_then(exposure);
        photo.extend(exposure.map(|value| Entry::rationals(0x829A, &[value])));
        let f_number = self.f_number.and_then(|f| rational(f, 100));
        photo.extend(f_number.map(|value| Entry::rationals(0x829D, &[value])));
        let iso = self.iso.and_then(|iso| u16::try_from(iso).ok());
        photo.extend(iso.map(|iso| Entry::short(0x8827, iso)));
        photo.extend(written.as_deref().map(|date| Entry::text(0x9003, date)));
        photo.extend(zone.as_deref().map(|zone| Entry::text(0x9011, zone)));
        let focal = self.focal.and_then(|focal| u32::try_from(focal).ok());
        photo.extend(focal.map(|focal| Entry::rationals(0x920A, &[(focal, 1)])));

        let position = (self.position)
            .filter(|(lat, long)| lat.abs() <= 90. && long.abs() <= 180.)
            .map(|(lat, long)| {
                vec![
                    Entry::text(1, if lat < 0. { "S" } else { "N" }),
                    Entry::rationals(2, &degrees(lat)),
                    Entry::text(3, if long < 0. { "W" } else { "E" }),
                    Entry::rationals(4, &degrees(long)),
                ]
            })
            .unwrap_or_default();

        let mut main = Vec::new();
        // The whole block holds in 64 KB: a name far too long would lose it all.
        let camera: Option<String> =
            (self.camera.as_deref()).map(|name| name.trim().chars().take(200).collect());
        let camera = camera.filter(|name| !name.is_empty());
        main.extend(camera.map(|name| Entry::text(0x0110, &name)));
        // Upright: the edits have turned it.
        main.push(Entry::short(0x0112, 1));
        main.push(Entry::text(0x0131, "Redseat"));
        main.extend(written.as_deref().map(|date| Entry::text(0x0132, date)));
        // Where the two other blocks start, right after this one.
        let pointers = [(0x8769, &photo), (0x8825, &position)];
        let kept = pointers.iter().filter(|(_, block)| !block.is_empty());
        let mut at = HEADER + block_size(&main) + 12 * kept.clone().count() as u32;
        for (tag, block) in kept.clone() {
            main.push(Entry {
                tag: *tag,
                kind: 4,
                count: 1,
                data: at.to_le_bytes().to_vec(),
            });
            at += block_size(block);
        }
        let mut out = b"II\x2a\0\x08\0\0\0".to_vec();
        for block in [&main].into_iter().chain(kept.map(|(_, block)| *block)) {
            write_block(&mut out, block);
        }
        out
    }
}

/// `photo` as a JPEG of `quality` (1 to 100) with `infos`.
pub(super) fn to_jpeg(
    photo: &DecodedPhoto,
    quality: u8,
    infos: &PhotoInfos,
) -> Result<Vec<u8>, String> {
    let jpeg = crate::app::photos::encode_jpeg(photo, quality)?;
    let exif = infos.exif();
    let Ok(length) = u16::try_from(exif.len() + 8) else {
        return Ok(jpeg);
    };
    // Right after the start marker, where every reader looks.
    let (start, rest) = jpeg.split_at_checked(2).ok_or("the photo is empty")?;
    let mut out = Vec::with_capacity(jpeg.len() + exif.len() + 10);
    out.extend_from_slice(start);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(&exif);
    out.extend_from_slice(rest);
    Ok(out)
}

const HEADER: u32 = 8;

/// A field of a TIFF block, its data in little endian.
struct Entry {
    tag: u16,
    kind: u16,
    count: u32,
    data: Vec<u8>,
}

impl Entry {
    fn text(tag: u16, text: &str) -> Self {
        // ASCII only, ended by a zero.
        let mut data: Vec<u8> = (text.chars())
            .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
            .collect();
        data.push(0);
        Entry {
            tag,
            kind: 2,
            count: data.len() as u32,
            data,
        }
    }

    fn short(tag: u16, value: u16) -> Self {
        Entry {
            tag,
            kind: 3,
            count: 1,
            data: value.to_le_bytes().to_vec(),
        }
    }

    fn rationals(tag: u16, values: &[(u32, u32)]) -> Self {
        Entry {
            tag,
            kind: 5,
            count: values.len() as u32,
            data: (values.iter())
                .flat_map(|(up, down)| [up.to_le_bytes(), down.to_le_bytes()])
                .flatten()
                .collect(),
        }
    }

    /// The bytes it takes after its block's fields: none when they fit in the field.
    fn outside(&self) -> u32 {
        match self.data.len() {
            0..=4 => 0,
            length => length.next_multiple_of(2) as u32,
        }
    }
}

fn block_size(block: &[Entry]) -> u32 {
    let outside: u32 = block.iter().map(Entry::outside).sum();
    2 + 12 * block.len() as u32 + 4 + outside
}

/// Adds `block` at the end of `out`, its fields by tag as they must be.
fn write_block(out: &mut Vec<u8>, block: &[Entry]) {
    let mut entries: Vec<&Entry> = block.iter().collect();
    entries.sort_by_key(|entry| entry.tag);
    let mut at = out.len() as u32 + 2 + 12 * entries.len() as u32 + 4;
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for entry in &entries {
        out.extend_from_slice(&entry.tag.to_le_bytes());
        out.extend_from_slice(&entry.kind.to_le_bytes());
        out.extend_from_slice(&entry.count.to_le_bytes());
        if entry.outside() == 0 {
            let mut inline = entry.data.clone();
            inline.resize(4, 0);
            out.extend_from_slice(&inline);
        } else {
            out.extend_from_slice(&at.to_le_bytes());
            at += entry.outside();
        }
    }
    // No other block follows.
    out.extend_from_slice(&[0; 4]);
    for entry in entries.iter().filter(|entry| entry.outside() > 0) {
        out.extend_from_slice(&entry.data);
        out.resize(out.len().next_multiple_of(2), 0);
    }
}

/// `None` for what is no measure: 0, less, or no number.
fn rational(value: f64, down: u32) -> Option<(u32, u32)> {
    let up = (value * f64::from(down)).round();
    (1. ..=f64::from(u32::MAX))
        .contains(&up)
        .then_some((up as u32, down))
}

/// `1/250` or `2` as a fraction.
fn exposure(text: &str) -> Option<(u32, u32)> {
    let text = text.trim().trim_end_matches(['s', ' ']);
    match text.split_once('/') {
        Some((up, down)) => {
            let part = |text: &str| text.trim().parse().ok().filter(|part| *part > 0);
            Some((part(up)?, part(down)?))
        }
        None => {
            let seconds: f64 = text.parse().ok()?;
            // Short ones are under a thousandth of a second.
            rational(seconds, if seconds < 1. { 1_000_000 } else { 1000 })
        }
    }
}

/// Degrees, minutes and seconds, whatever the side.
fn degrees(value: f64) -> [(u32, u32); 3] {
    // In thousandths of a second: rounded once, a second never reaches 60.
    let total = (value.abs() * 3_600_000.).round() as u64;
    [
        ((total / 3_600_000) as u32, 1),
        ((total / 60_000 % 60) as u32, 1),
        ((total % 60_000) as u32, 1000),
    ]
}
