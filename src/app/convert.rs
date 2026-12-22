//! Video conversions: the server makes a new video from a media's, trimmed, framed,
//! resized, re-encoded, with a watermark or timed texts over it, and adds it to the
//! library. The web app's `DialogEditVideo.svelte` (the editor), `MediasList.svelte`
//! (the grid's Convert menu) and `LibraryConvertStore.ts` (the conversions under
//! way).
//!
//! - [`ConvertForm`]: the editor's fields as the user types them, what is wrong with
//!   them ([`ConvertForm::errors`], the web app's wording), the request they make
//!   ([`ConvertForm::request`]) and the frame the output keeps
//!   ([`ConvertForm::frame`]), for a preview.
//! - [`Quality`] and [`crf_request`]: the grid's one-click conversions; [`vmaf_request`]
//!   the automatic one, at a target quality ([`QualityMode`]).
//! - [`ConvertPreset`]: settings saved under a name, in the web app's JSON.
//! - [`Conversions`] (feature `mirror`): the server's conversions as its events tell
//!   them, started from here or elsewhere, with their progress.

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::types::media::Media;
use rs_plugin_common_interfaces::video::{
    RsVideoCodec, RsVideoFormat, VideoAlignment, VideoConvertInterval, VideoConvertRequest,
    VideoDenoise, VideoOverlay, VideoOverlayPosition, VideoOverlayType, VideoTextOverlay,
};

#[cfg(feature = "mirror")]
mod conversions;
#[cfg(test)]
mod tests;

#[cfg(feature = "mirror")]
pub use conversions::{Conversion, ConversionStatus, Conversions};

/// The largest width, height or crop side the editor accepts, in pixels.
pub const MAX_SIDE: u32 = 16384;
/// The highest frame rate the editor accepts.
pub const MAX_FRAMERATE: u32 = 240;
/// The highest CRF (lower is better quality).
pub const MAX_CRF: u32 = 63;
/// The target quality of an automatic conversion, unless the user picks another: the
/// VMAF score (0 to 100) the converted video keeps against its source. 93 shows no
/// difference for almost everyone, with files noticeably smaller than 95, which keeps
/// even the hardest scene the same.
pub const DEFAULT_VMAF: f32 = 93.0;
/// The largest text overlay font size, in output pixels.
pub const MAX_FONT_SIZE: u32 = 512;
/// The aspect ratios the editor offers, besides the original.
pub const RATIOS: [&str; 4] = ["1/1", "16/9", "9/16", "4/5"];
/// The formats the editor offers.
pub const FORMATS: [RsVideoFormat; 3] =
    [RsVideoFormat::Mp4, RsVideoFormat::WebM, RsVideoFormat::Mkv];
/// The codecs the editor offers; `None` copies the source's.
pub const CODECS: [Option<RsVideoCodec>; 4] = [
    None,
    Some(RsVideoCodec::H264),
    Some(RsVideoCodec::H265),
    Some(RsVideoCodec::AV1),
];
/// Where a watermark can go.
pub const WATERMARK_POSITIONS: [VideoOverlayPosition; 4] = [
    VideoOverlayPosition::TopLeft,
    VideoOverlayPosition::TopRight,
    VideoOverlayPosition::BottomLeft,
    VideoOverlayPosition::BottomRight,
];
/// Where a text can go.
pub const TEXT_POSITIONS: [VideoOverlayPosition; 7] = [
    VideoOverlayPosition::TopLeft,
    VideoOverlayPosition::TopCenter,
    VideoOverlayPosition::TopRight,
    VideoOverlayPosition::Center,
    VideoOverlayPosition::BottomLeft,
    VideoOverlayPosition::BottomCenter,
    VideoOverlayPosition::BottomRight,
];
/// The alignments of an aspect ratio's crop.
pub const ALIGNMENTS: [VideoAlignment; 3] = [
    VideoAlignment::Left,
    VideoAlignment::Center,
    VideoAlignment::Right,
];

/// A new conversion id, as the web app's `nanoid()`: 22 URL-safe characters.
pub fn new_id() -> String {
    let bytes = redseat_crypto::random_iv().unwrap_or_else(|_| {
        // No random source: the clock still tells two conversions apart.
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&crate::client::now_ms().to_le_bytes());
        bytes
    });
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// A format's name: "MP4", "WebM", "MKV".
pub fn format_label(format: &RsVideoFormat) -> String {
    match format {
        RsVideoFormat::WebM => "WebM".to_owned(),
        other => other.to_string().to_uppercase(),
    }
}

/// A codec's name: "Copy source", "H.264", "HEVC", "AV1".
pub fn codec_label(codec: Option<&RsVideoCodec>) -> String {
    match codec {
        None => "Copy source".to_owned(),
        Some(RsVideoCodec::H264) => "H.264".to_owned(),
        Some(RsVideoCodec::H265) => "HEVC".to_owned(),
        Some(RsVideoCodec::AV1) => "AV1".to_owned(),
        Some(other) => other.to_string(),
    }
}

/// A position's name: "Top left", "Center"...
pub fn position_label(position: &VideoOverlayPosition) -> &'static str {
    match position {
        VideoOverlayPosition::TopLeft => "Top left",
        VideoOverlayPosition::TopRight => "Top right",
        VideoOverlayPosition::TopCenter => "Top center",
        VideoOverlayPosition::BottomLeft => "Bottom left",
        VideoOverlayPosition::BottomRight => "Bottom right",
        VideoOverlayPosition::BottomCenter => "Bottom center",
        VideoOverlayPosition::Center => "Center",
    }
}

/// An alignment's name: "Left", "Center", "Right".
pub fn alignment_label(alignment: &VideoAlignment) -> &'static str {
    match alignment {
        VideoAlignment::Left => "Left",
        VideoAlignment::Center => "Center",
        VideoAlignment::Right => "Right",
    }
}

/// A time as the editor shows it: `m:ss` or `h:mm:ss`, with tenths when there are.
pub fn format_time(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    let tenths = (seconds * 10.0).round() as u64;
    let whole = super::text::duration(tenths / 10);
    match tenths % 10 {
        0 => whole,
        tenth => format!("{whole}.{tenth}"),
    }
}

/// A time as typed: seconds (`90`, `12.5`), `m:ss` or `h:mm:ss`, with decimals on the
/// seconds. `None` when it is not one.
pub fn parse_time(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let (last, units) = parts.split_last()?;
    let seconds: f64 = last.trim().parse().ok()?;
    if !seconds.is_finite() || seconds < 0.0 || (!units.is_empty() && seconds >= 60.0) {
        return None;
    }
    let mut total = 0.0;
    for (index, unit) in units.iter().enumerate() {
        let value: u32 = unit.trim().parse().ok()?;
        // The minutes of h:mm:ss stay under an hour.
        if index > 0 && value >= 60 {
            return None;
        }
        total = total * 60.0 + f64::from(value);
    }
    Some(total * 60.0 + seconds)
}

/// An aspect ratio as typed, `16/9` or `16:9`: its width over its height, each a whole
/// number from 1 to 65535.
pub fn parse_ratio(text: &str) -> Option<f64> {
    let (width, height) = text.trim().split_once(['/', ':'])?;
    let width: u32 = width.trim().parse().ok()?;
    let height: u32 = height.trim().parse().ok()?;
    let range = 1..=65535;
    (range.contains(&width) && range.contains(&height))
        .then(|| f64::from(width) / f64::from(height))
}

/// A whole number field: `Ok(None)` when empty, `Err(())` when not a whole number in
/// `range`.
fn whole(text: &str, range: std::ops::RangeInclusive<u32>) -> Result<Option<u32>, ()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match text.parse::<u32>() {
        Ok(value) if range.contains(&value) => Ok(Some(value)),
        _ => Err(()),
    }
}

/// A color as typed (`FFFFFF`, `#ff8800`): its six hex digits, upper case.
pub fn parse_color(text: &str) -> Option<String> {
    let hex = text.trim().trim_start_matches('#');
    (hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| hex.to_uppercase())
}

/// A media's duration in seconds, when known.
pub fn media_duration(media: &Media) -> Option<f64> {
    media.duration.filter(|d| *d > 0).map(|d| d as f64)
}

// --- One-click conversions

/// The grid's one-click conversions: HEVC or AV1 in MP4 at a target quality (VMAF) the
/// server keeps with the smallest file, never changing the picture (a frame rate
/// or size change would make the server refuse the target).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    /// No visible difference, even in the hardest scenes (VMAF 95).
    Same,
    /// As [`Self::Same`], in AV1: smaller files, for players that read it.
    Av1Same,
    /// A slight difference only side by side, on a large screen (VMAF 90).
    Good,
    /// Softer on a TV, fine on a phone or a laptop (VMAF 85).
    Phone,
}

impl Quality {
    pub const ALL: [Quality; 4] = [
        Quality::Same,
        Quality::Av1Same,
        Quality::Good,
        Quality::Phone,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Quality::Same => "Same Quality",
            Quality::Av1Same => "AV1 Same Quality",
            Quality::Good => "Good Quality",
            Quality::Phone => "Phone Quality",
        }
    }

    pub fn codec(self) -> RsVideoCodec {
        match self {
            Quality::Av1Same => RsVideoCodec::AV1,
            Quality::Same | Quality::Good | Quality::Phone => RsVideoCodec::H265,
        }
    }

    /// The target quality the server keeps: the VMAF score against the source.
    pub fn vmaf(self) -> f32 {
        match self {
            Quality::Same | Quality::Av1Same => 95.0,
            Quality::Good => 90.0,
            Quality::Phone => 85.0,
        }
    }

    /// The CRF for a video of `media`'s size (the web app's table, larger videos
    /// taking a higher one), sent beside the target: what a server that cannot
    /// measure the target (an older one, one without libvmaf) converts with.
    pub fn crf(self, media: &Media) -> u16 {
        let side = media.width.unwrap_or(0).max(media.height.unwrap_or(0));
        // 4K, 2K, Full HD and smaller.
        let size = match side {
            s if s >= 3840 => 0,
            s if s >= 2560 => 1,
            _ => 2,
        };
        let table: [u16; 3] = match self {
            Quality::Same => [26, 25, 24],
            // AV1's scale is longer (0 to 63).
            Quality::Av1Same => [30, 29, 28],
            Quality::Good => [30, 27, 26],
            Quality::Phone => [36, 34, 32],
        };
        table[size]
    }

    /// The request converting `media`: its target, and its CRF for a server that
    /// cannot measure the target.
    pub fn request(self, media: &Media) -> VideoConvertRequest {
        VideoConvertRequest {
            codec: Some(self.codec()),
            crf: Some(self.crf(media)),
            ..vmaf_request(self.vmaf())
        }
    }
}

/// A one-click conversion at the CRF the user gave: HEVC in MP4.
pub fn crf_request(crf: u16) -> VideoConvertRequest {
    VideoConvertRequest {
        id: new_id(),
        format: RsVideoFormat::Mp4,
        codec: Some(RsVideoCodec::H265),
        crf: Some(crf),
        ..Default::default()
    }
}

/// A one-click automatic conversion: HEVC in MP4, the server picking the highest CRF
/// that keeps `target` ([`DEFAULT_VMAF`] unless the user gave another).
pub fn vmaf_request(target: f32) -> VideoConvertRequest {
    VideoConvertRequest {
        id: new_id(),
        format: RsVideoFormat::Mp4,
        codec: Some(RsVideoCodec::H265),
        vmaf: Some(target),
        ..Default::default()
    }
}

/// A target quality as typed: a number above 0, up to 100. `None` when it is not one.
pub fn parse_vmaf(text: &str) -> Option<f32> {
    let value: f32 = text.trim().parse().ok()?;
    (value.is_finite() && value > 0.0 && value <= 100.0).then_some(value)
}

/// The least saving the editor accepts, in percent of the source's size: empty for none
/// (`Some(None)`), else a number from 0 to 100; `None` when not one.
pub fn parse_min_gain(text: &str) -> Option<Option<f32>> {
    let text = text.trim();
    if text.is_empty() {
        return Some(None);
    }
    let value: f32 = text.trim_end_matches('%').trim().parse().ok()?;
    (value.is_finite() && (0.0..=100.0).contains(&value)).then_some(Some(value))
}

/// The denoising levels, as the editor offers them after "Off".
pub const DENOISE: [VideoDenoise; 3] = [
    VideoDenoise::Light,
    VideoDenoise::Medium,
    VideoDenoise::Strong,
];

/// A denoising level's name: "Off", "Light", "Medium", "Strong".
pub fn denoise_label(denoise: Option<VideoDenoise>) -> &'static str {
    match denoise {
        None => "Off",
        Some(VideoDenoise::Light) => "Light",
        Some(VideoDenoise::Medium) => "Medium",
        Some(VideoDenoise::Strong) => "Strong",
    }
}

/// What a conversion saved, from the server's percent (`ConvertProgress::gain`): "63%
/// smaller", "3% larger", "same size".
pub fn gain_text(gain: f32) -> String {
    let percent = gain.round();
    if percent > 0.0 {
        format!("{percent:.0}% smaller")
    } else if percent < 0.0 {
        format!("{:.0}% larger", -percent)
    } else {
        "same size".to_owned()
    }
}

/// A target quality as the editor shows it: `93`, `95.5`.
pub fn format_vmaf(target: f32) -> String {
    if target.fract() == 0.0 {
        format!("{target:.0}")
    } else {
        target.to_string()
    }
}

/// How a re-encode picks its quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QualityMode {
    /// The CRF the user gives, the same for the whole video.
    #[default]
    Fixed,
    /// The server measures samples of the video and picks the highest CRF that keeps a
    /// target quality: the smallest file with no visible difference. Only for a plain
    /// re-encode ([`ConvertForm::automatic_unavailable`]); with a plugin's converter too,
    /// the server measuring before it hands the video over.
    Automatic,
}

impl QualityMode {
    pub const ALL: [QualityMode; 2] = [QualityMode::Automatic, QualityMode::Fixed];

    /// "Automatic", "Fixed quality".
    pub fn label(self) -> &'static str {
        match self {
            QualityMode::Automatic => "Automatic",
            QualityMode::Fixed => "Fixed quality",
        }
    }

    /// What it does, in a few words.
    pub fn description(self) -> &'static str {
        match self {
            QualityMode::Automatic => "Smallest file with no visible difference",
            QualityMode::Fixed => "The same CRF for the whole video",
        }
    }
}

/// The settings of a conversion saved under a name, as the web app keeps them
/// (`convert_presets_<library>`): the app stores them, per library.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertPreset {
    pub name: String,
    pub preset: VideoConvertRequest,
    /// The video convert plugin that runs it, `None` for the server's converter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
}

impl ConvertPreset {
    /// The request for one more conversion with these settings: a new id.
    pub fn request(&self) -> VideoConvertRequest {
        VideoConvertRequest {
            id: new_id(),
            ..self.preset.clone()
        }
    }
}

// --- The editor

/// A watermark over the video: one of the library's images.
#[derive(Debug, Clone, PartialEq)]
pub struct WatermarkForm {
    /// Its name ([`crate::LibraryApi::watermarks`]).
    pub name: String,
    pub position: VideoOverlayPosition,
    /// Its width, in percent of the video's.
    pub size: u8,
    /// In percent.
    pub opacity: u8,
}

impl WatermarkForm {
    pub fn new(name: &str) -> Self {
        WatermarkForm {
            name: name.to_owned(),
            position: VideoOverlayPosition::TopRight,
            size: 30,
            opacity: 40,
        }
    }
}

/// A text shown over the video for a while, its fields as typed.
#[derive(Debug, Clone, PartialEq)]
pub struct TextForm {
    pub text: String,
    pub position: VideoOverlayPosition,
    /// In output pixels.
    pub font_size: String,
    /// In percent.
    pub opacity: String,
    /// From the edges, in output pixels.
    pub margin: String,
    /// Six hex digits.
    pub color: String,
    pub shadow: String,
    /// Times in the source ([`parse_time`]).
    pub start: String,
    pub end: String,
}

impl TextForm {
    /// A new text, from `start` to `end` seconds.
    pub fn new(start: f64, end: f64) -> Self {
        TextForm {
            text: "Overlay".to_owned(),
            position: VideoOverlayPosition::BottomLeft,
            font_size: "36".to_owned(),
            opacity: "80".to_owned(),
            margin: "0".to_owned(),
            color: "FFFFFF".to_owned(),
            shadow: "000000".to_owned(),
            start: format_time(start),
            end: format_time(end),
        }
    }

    /// Its font size, when valid.
    pub fn font_size(&self) -> Option<u32> {
        whole(&self.font_size, 1..=MAX_FONT_SIZE).ok().flatten()
    }

    /// Its opacity from 0 to 1, when valid.
    pub fn opacity(&self) -> Option<f32> {
        whole(&self.opacity, 0..=100)
            .ok()
            .flatten()
            .map(|o| o as f32 / 100.0)
    }

    /// Its margin, when valid.
    pub fn margin(&self) -> Option<u32> {
        whole(&self.margin, 0..=MAX_SIDE).ok().flatten()
    }

    /// Whether it shows at `seconds` of the source.
    pub fn shows_at(&self, seconds: f64) -> bool {
        match (parse_time(&self.start), parse_time(&self.end)) {
            (Some(start), Some(end)) => (start..end).contains(&seconds),
            _ => true,
        }
    }

    /// What is wrong with it, the first thing only. `number` counts from 1.
    fn error(&self, number: usize, duration: Option<f64>) -> Option<String> {
        let name = format!("Text overlay {number}");
        if self.text.trim().is_empty() {
            return Some(format!("{name} needs text."));
        }
        if self.font_size().is_none() {
            return Some(format!(
                "{name} needs a font size between 1 and {MAX_FONT_SIZE}."
            ));
        }
        if self.opacity().is_none() {
            return Some(format!("{name} opacity must be between 0% and 100%."));
        }
        if self.margin().is_none() {
            return Some(format!("{name} margin must be a non-negative number."));
        }
        if parse_color(&self.color).is_none() || parse_color(&self.shadow).is_none() {
            return Some(format!(
                "{name} colors must be six hex digits, like FFFFFF."
            ));
        }
        let (Some(start), Some(end)) = (parse_time(&self.start), parse_time(&self.end)) else {
            return Some(format!("{name} needs a valid start and end time."));
        };
        if end <= start {
            return Some(format!("{name} must end after it starts."));
        }
        if duration.is_some_and(|d| end > d.ceil()) {
            return Some(format!("{name} must end within the video duration."));
        }
        None
    }

    fn overlay(&self) -> VideoTextOverlay {
        let margin = self.margin().map(|m| m as i32);
        VideoTextOverlay {
            text: self.text.clone(),
            font_color: parse_color(&self.color),
            position: self.position.clone(),
            margin_vertical: margin,
            margin_horizontal: margin,
            font_size: self.font_size().unwrap_or(36) as i32,
            opacity: self.opacity(),
            shadow_color: parse_color(&self.shadow),
            start: parse_time(&self.start).map(|s| s.round() as u32),
            end: parse_time(&self.end).map(|s| s.round() as u32),
            ..Default::default()
        }
    }

    fn from_overlay(overlay: &VideoTextOverlay, duration: Option<f64>) -> Self {
        let margin = overlay.margin_horizontal.or(overlay.margin_vertical);
        TextForm {
            text: overlay.text.clone(),
            position: overlay.position.clone(),
            font_size: overlay.font_size.to_string(),
            opacity: ((overlay.opacity.unwrap_or(0.8) * 100.0).round() as u32).to_string(),
            margin: margin.unwrap_or(0).max(0).to_string(),
            color: overlay
                .font_color
                .clone()
                .unwrap_or_else(|| "FFFFFF".to_owned()),
            shadow: (overlay.shadow_color.clone()).unwrap_or_else(|| "000000".to_owned()),
            start: format_time(f64::from(overlay.start.unwrap_or(0))),
            end: format_time(
                (overlay.end.map(f64::from))
                    .or(duration)
                    .unwrap_or_default(),
            ),
        }
    }
}

/// The part of the (resized) source the output keeps, for a preview: fractions of
/// the source's frame, and the output's size in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    /// The output's size, in pixels.
    pub output: (f64, f64),
}

/// The editor's fields as the user types them. Empty fields keep the source's value.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvertForm {
    /// The trim, as times in the source ([`parse_time`]).
    pub start: String,
    pub end: String,
    /// An aspect ratio to crop to (`16/9`), empty for the source's.
    pub ratio: String,
    pub alignment: VideoAlignment,
    /// The output size, in pixels.
    pub width: String,
    pub height: String,
    /// A centered crop after resizing, in pixels.
    pub crop_width: String,
    pub crop_height: String,
    pub watermark: Option<WatermarkForm>,
    pub texts: Vec<TextForm>,
    pub format: RsVideoFormat,
    /// `None` copies the source's.
    pub codec: Option<RsVideoCodec>,
    /// A CRF the user gives, or a target quality the server keeps.
    pub quality_mode: QualityMode,
    /// The CRF, in [`QualityMode::Fixed`].
    pub crf: String,
    /// The target quality ([`parse_vmaf`]), in [`QualityMode::Automatic`].
    pub vmaf: String,
    /// The least the new file must save, in percent ([`parse_min_gain`]), empty for
    /// none: saving less, the server keeps only the source.
    pub min_gain: String,
    /// Noise removed before encoding, `None` for none ([`Self::set_denoise`]).
    pub denoise: Option<VideoDenoise>,
    pub framerate: String,
    pub no_audio: bool,
    /// The video convert plugin that runs it, `None` for the server's converter.
    pub plugin: Option<String>,
}

impl Default for ConvertForm {
    fn default() -> Self {
        ConvertForm {
            start: String::new(),
            end: String::new(),
            ratio: String::new(),
            alignment: VideoAlignment::Center,
            width: String::new(),
            height: String::new(),
            crop_width: String::new(),
            crop_height: String::new(),
            watermark: None,
            texts: Vec::new(),
            format: RsVideoFormat::Mp4,
            codec: None,
            quality_mode: QualityMode::Fixed,
            crf: String::new(),
            vmaf: format_vmaf(DEFAULT_VMAF),
            min_gain: String::new(),
            denoise: None,
            framerate: String::new(),
            no_audio: false,
            plugin: None,
        }
    }
}

impl ConvertForm {
    /// The form a preset fills (the web app's `restorePreset`).
    pub fn from_preset(preset: &ConvertPreset, duration: Option<f64>) -> Self {
        let request = &preset.preset;
        let interval = request.intervals.first();
        let format = if FORMATS.contains(&request.format) {
            request.format.clone()
        } else {
            RsVideoFormat::Mp4
        };
        let codec = request
            .codec
            .clone()
            .filter(|c| CODECS.contains(&Some(c.clone())));
        let text = |value: Option<String>| value.unwrap_or_default();
        let number = |value: Option<u16>| value.map(|v| v.to_string()).unwrap_or_default();
        ConvertForm {
            start: interval.map(|i| format_time(i.start)).unwrap_or_default(),
            end: interval
                .and_then(|i| i.duration.map(|d| i.start + d))
                .map(format_time)
                .unwrap_or_default(),
            ratio: text(request.aspect_ratio.clone()),
            alignment: (request.aspect_ratio_alignment.clone()).unwrap_or(VideoAlignment::Center),
            width: text(request.width.clone()),
            height: text(request.height.clone()),
            crop_width: number(request.crop_width),
            crop_height: number(request.crop_height),
            watermark: request.overlay.as_ref().map(|overlay| WatermarkForm {
                name: overlay.path.clone(),
                position: overlay.position.clone(),
                size: (overlay.ratio * 100.0).round().clamp(1.0, 100.0) as u8,
                opacity: (overlay.opacity * 100.0).round().clamp(0.0, 100.0) as u8,
            }),
            texts: (request.texts.iter().flatten())
                .map(|t| TextForm::from_overlay(t, duration))
                .collect(),
            format,
            codec,
            quality_mode: match request.vmaf {
                Some(_) => QualityMode::Automatic,
                None => QualityMode::Fixed,
            },
            crf: number(request.crf),
            vmaf: format_vmaf(request.vmaf.unwrap_or(DEFAULT_VMAF)),
            min_gain: request.min_gain.map(format_vmaf).unwrap_or_default(),
            denoise: request.denoise,
            framerate: number(request.framerate),
            no_audio: request.no_audio,
            plugin: preset.plugin.clone(),
        }
    }

    /// Turns the watermark on with `name` (the first of the library's), or off. A
    /// watermark needs a codec: HEVC when it copied the source's.
    pub fn set_watermark(&mut self, name: Option<&str>) {
        self.watermark = name.map(WatermarkForm::new);
        self.overlays_need_codec();
    }

    /// Adds a text after the others, to the end of the video. A text needs a codec:
    /// HEVC when it copied the source's.
    pub fn add_text(&mut self, duration: Option<f64>) {
        let start = (self.texts.iter())
            .filter_map(|t| parse_time(&t.end))
            .fold(0.0, f64::max);
        let end = duration.unwrap_or(start + 5.0).max(start);
        self.texts.push(TextForm::new(start, end));
        self.overlays_need_codec();
    }

    /// Turns denoising on at `denoise`, or off. Denoising re-encodes: HEVC when it
    /// copied the source's.
    pub fn set_denoise(&mut self, denoise: Option<VideoDenoise>) {
        self.denoise = denoise;
        if denoise.is_some() && self.codec.is_none() {
            self.codec = Some(RsVideoCodec::H265);
        }
    }

    /// Picks how the quality is chosen. Automatic needs a codec: HEVC when it copied
    /// the source's.
    pub fn set_quality_mode(&mut self, mode: QualityMode) {
        self.quality_mode = mode;
        if mode == QualityMode::Automatic && self.codec.is_none() {
            self.codec = Some(RsVideoCodec::H265);
        }
    }

    /// Why [`QualityMode::Automatic`] cannot be used with the other fields, `None` when
    /// it can: the server measures only a plain re-encode (no trim, framing, frame rate,
    /// watermark or texts), whichever converter runs it. The UI disables the choice with
    /// this reason.
    pub fn automatic_unavailable(&self) -> Option<&'static str> {
        let set = |text: &str| !text.trim().is_empty();
        if set(&self.start) || set(&self.end) {
            Some("Automatic quality can't be used with a trim.")
        } else if self.has_framing() {
            Some("Automatic quality can't be used with a resize, crop or aspect ratio.")
        } else if set(&self.framerate) {
            Some("Automatic quality can't be used with a frame rate change.")
        } else if self.watermark.is_some() || !self.texts.is_empty() {
            Some("Automatic quality can't be used with a watermark or texts.")
        } else {
            None
        }
    }

    /// Whether [`QualityMode::Automatic`] can be used with the other fields.
    pub fn automatic_available(&self) -> bool {
        self.automatic_unavailable().is_none()
    }

    fn automatic(&self) -> bool {
        self.quality_mode == QualityMode::Automatic
    }

    fn overlays_need_codec(&mut self) {
        if (self.watermark.is_some() || !self.texts.is_empty()) && self.codec.is_none() {
            self.codec = Some(RsVideoCodec::H265);
        }
    }

    /// Clears the framing: ratio, alignment, size and crop.
    pub fn reset_framing(&mut self) {
        self.ratio.clear();
        self.alignment = VideoAlignment::Center;
        self.width.clear();
        self.height.clear();
        self.crop_width.clear();
        self.crop_height.clear();
    }

    /// Whether the framing changes the source's frame.
    pub fn has_framing(&self) -> bool {
        [
            &self.ratio,
            &self.width,
            &self.height,
            &self.crop_width,
            &self.crop_height,
        ]
        .iter()
        .any(|field| !field.trim().is_empty())
    }

    /// What the framing does, in a few words: "16/9 crop", "Custom crop", "Resized
    /// output", "Source frame".
    pub fn framing_label(&self) -> String {
        if !self.ratio.trim().is_empty() {
            format!("{} crop", self.ratio.trim())
        } else if !self.crop_width.trim().is_empty() || !self.crop_height.trim().is_empty() {
            "Custom crop".to_owned()
        } else if !self.width.trim().is_empty() || !self.height.trim().is_empty() {
            "Resized output".to_owned()
        } else {
            "Source frame".to_owned()
        }
    }

    /// The trimmed output's length in seconds, when the trim is valid and the
    /// source's duration known.
    pub fn trim_length(&self, duration: Option<f64>) -> Option<f64> {
        let duration = duration?;
        let start = self.trim_point(&self.start)?.unwrap_or(0.0);
        let end = self.trim_point(&self.end)?.unwrap_or(duration);
        (end > start).then_some(end - start)
    }

    /// A trim field: `Some(None)` when empty, `None` when not a time.
    fn trim_point(&self, text: &str) -> Option<Option<f64>> {
        if text.trim().is_empty() {
            Some(None)
        } else {
            parse_time(text).map(Some)
        }
    }

    /// The part of a `source` frame (width, height) the output keeps (the web app's
    /// preview): resized, then the custom crop, then the aspect ratio's crop. Fields
    /// not valid are left out.
    pub fn frame(&self, source: (f64, f64)) -> Frame {
        let (source_width, source_height) = source;
        let full = Frame {
            left: 0.0,
            top: 0.0,
            width: 1.0,
            height: 1.0,
            output: source,
        };
        if source_width <= 0.0 || source_height <= 0.0 {
            return full;
        }
        let side = |text: &str| whole(text, 1..=MAX_SIDE).ok().flatten().map(f64::from);
        let (width, height) = (side(&self.width), side(&self.height));
        let scaled_width = width
            .or(height.map(|h| source_width * h / source_height))
            .unwrap_or(source_width);
        let scaled_height = height
            .or(width.map(|w| source_height * w / source_width))
            .unwrap_or(source_height);

        let (mut left, mut top) = (0.0, 0.0);
        let (mut kept_width, mut kept_height) = (scaled_width, scaled_height);
        if let (Some(crop_width), Some(crop_height)) =
            (side(&self.crop_width), side(&self.crop_height))
            && crop_width <= kept_width
            && crop_height <= kept_height
        {
            left += (kept_width - crop_width) / 2.0;
            top += (kept_height - crop_height) / 2.0;
            (kept_width, kept_height) = (crop_width, crop_height);
        }

        if let Some(ratio) = parse_ratio(&self.ratio) {
            let square = (ratio - 1.0).abs() < f64::EPSILON;
            let (ratio_width, ratio_height) = if square {
                let side = kept_width.min(kept_height);
                (side, side)
            } else if kept_width >= kept_height {
                (kept_height * ratio, kept_height)
            } else {
                (kept_width, kept_width / ratio)
            };
            if ratio_width <= kept_width && ratio_height <= kept_height {
                match (&self.alignment, square) {
                    (VideoAlignment::Center, _) | (_, true) => {
                        left += (kept_width - ratio_width) / 2.0;
                        top += (kept_height - ratio_height) / 2.0;
                    }
                    (VideoAlignment::Right, _) => left += kept_width - ratio_width,
                    (VideoAlignment::Left, _) => {}
                }
                (kept_width, kept_height) = (ratio_width, ratio_height);
            }
        }

        Frame {
            left: left / scaled_width,
            top: top / scaled_height,
            width: kept_width / scaled_width,
            height: kept_height / scaled_height,
            output: (kept_width, kept_height),
        }
    }

    /// What is wrong with the fields, in the web app's wording; empty when the form
    /// can be sent. `duration`: the source's, in seconds, when known.
    pub fn errors(&self, duration: Option<f64>) -> Vec<String> {
        let mut errors = Vec::new();
        let start = self.trim_point(&self.start);
        let end = self.trim_point(&self.end);
        if start.is_none() {
            errors.push("Trim start must be a time, like 1:05 or 65.".to_owned());
        }
        match end {
            None => errors.push("Trim end must be a time, like 1:05 or 65.".to_owned()),
            Some(Some(end)) if end <= 0.0 => {
                errors.push("Trim end time must be a positive number of seconds.".to_owned());
            }
            _ => {}
        }
        let (start, end) = (start.flatten(), end.flatten());
        if (start.is_some() || end.is_some()) && duration.is_none() {
            errors.push("Wait for the video duration before selecting a trim range.".to_owned());
        }
        if let Some(duration) = duration {
            // The server's duration is whole seconds: the last one counts.
            let duration = duration.ceil();
            if start.is_some_and(|s| s > duration) {
                errors.push("Trim start time must be within the source duration.".to_owned());
            }
            if end.is_some_and(|e| e > duration) {
                errors.push("Trim end time must be within the source duration.".to_owned());
            }
        }
        if let (Some(start), Some(end)) = (start, end)
            && end <= start
        {
            errors.push("Trim end time must be later than the start time.".to_owned());
        }

        for (label, value, maximum) in [
            ("Width", &self.width, MAX_SIDE),
            ("Height", &self.height, MAX_SIDE),
            ("Crop width", &self.crop_width, MAX_SIDE),
            ("Crop height", &self.crop_height, MAX_SIDE),
            ("Frame rate", &self.framerate, MAX_FRAMERATE),
        ] {
            if whole(value, 1..=maximum).is_err() {
                errors.push(format!(
                    "{label} must be a whole number between 1 and {maximum}."
                ));
            }
        }
        if self.automatic() {
            errors.extend(self.automatic_unavailable().map(str::to_owned));
            if self.codec.is_none() {
                errors.push("Automatic quality needs a codec: H.264, HEVC or AV1.".to_owned());
            }
            if parse_vmaf(&self.vmaf).is_none() {
                errors.push("Target quality must be a number above 0, up to 100.".to_owned());
            }
        } else if whole(&self.crf, 0..=MAX_CRF).is_err() {
            errors.push(format!(
                "CRF must be a whole number between 0 and {MAX_CRF}."
            ));
        }
        if parse_min_gain(&self.min_gain).is_none() {
            errors.push("Least saving must be a number from 0 to 100.".to_owned());
        }
        if self.denoise.is_some() && self.codec.is_none() {
            errors.push("Denoising needs a codec: H.264, HEVC or AV1.".to_owned());
        }
        if !self.ratio.trim().is_empty() && parse_ratio(&self.ratio).is_none() {
            errors
                .push("Aspect ratio must use whole numbers from 1 to 65535, like 16/9.".to_owned());
        }
        if let Some(watermark) = &self.watermark {
            if watermark.name.is_empty() {
                errors.push("Choose a watermark before converting.".to_owned());
            }
            if !(1..=100).contains(&watermark.size) {
                errors.push("Watermark size must be between 1% and 100%.".to_owned());
            }
            if watermark.opacity > 100 {
                errors.push("Watermark opacity must be between 0% and 100%.".to_owned());
            }
        }
        for (index, text) in self.texts.iter().enumerate() {
            errors.extend(text.error(index + 1, duration));
        }
        errors
    }

    /// The request the form makes, with a new id. Send it only when [`Self::errors`]
    /// is empty: fields not valid are left out.
    pub fn request(&self, duration: Option<f64>) -> VideoConvertRequest {
        let start = self.trim_point(&self.start).flatten();
        let end = self.trim_point(&self.end).flatten();
        let intervals = if start.is_some() || end.is_some() {
            let start = start.unwrap_or(0.0);
            let end = end.or(duration);
            vec![VideoConvertInterval {
                start,
                duration: end.map(|end| end - start),
                input: None,
            }]
        } else {
            Vec::new()
        };
        let small = |text: &str, max: u32| -> Option<u16> {
            whole(text, 0..=max)
                .ok()
                .flatten()
                .and_then(|v| u16::try_from(v).ok())
        };
        let text = |value: &str| Some(value.trim().to_owned()).filter(|v| !v.is_empty());
        VideoConvertRequest {
            id: new_id(),
            format: self.format.clone(),
            codec: self.codec.clone(),
            crf: (self.codec.as_ref())
                .filter(|_| !self.automatic())
                .and_then(|_| small(&self.crf, MAX_CRF)),
            vmaf: (self.codec.as_ref())
                .filter(|_| self.automatic())
                .and_then(|_| parse_vmaf(&self.vmaf)),
            min_gain: parse_min_gain(&self.min_gain).flatten(),
            denoise: self.denoise.filter(|_| self.codec.is_some()),
            no_audio: self.no_audio,
            width: text(&self.width),
            height: text(&self.height),
            framerate: small(&self.framerate, MAX_FRAMERATE),
            crop_width: small(&self.crop_width, MAX_SIDE),
            crop_height: small(&self.crop_height, MAX_SIDE),
            aspect_ratio: text(&self.ratio),
            aspect_ratio_alignment: Some(self.alignment.clone()),
            overlay: self.watermark.as_ref().map(|watermark| VideoOverlay {
                kind: VideoOverlayType::Watermark,
                path: watermark.name.clone(),
                position: watermark.position.clone(),
                margin: None,
                ratio: f32::from(watermark.size) / 100.0,
                opacity: f32::from(watermark.opacity) / 100.0,
            }),
            texts: (!self.texts.is_empty())
                .then(|| self.texts.iter().map(TextForm::overlay).collect()),
            intervals,
        }
    }

    /// The form saved as a preset named `name`.
    pub fn preset(&self, name: &str, duration: Option<f64>) -> ConvertPreset {
        ConvertPreset {
            name: name.trim().to_owned(),
            preset: self.request(duration),
            plugin: self.plugin.clone(),
        }
    }
}
