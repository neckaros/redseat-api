//! The editor's checks, request and frame (the web app's `DialogEditVideo.svelte`),
//! the one-click qualities, presets, and the conversions against the fake server.

use rs_plugin_common_interfaces::video::{
    RsVideoCodec, RsVideoFormat, VideoAlignment, VideoConvertRequest, VideoDenoise,
    VideoOverlayPosition,
};

use super::{
    ConvertForm, ConvertPreset, DEFAULT_VMAF, Quality, QualityMode, TextForm, crf_request,
    denoise_label, format_time, format_vmaf, gain_text, new_id, parse_color, parse_min_gain,
    parse_ratio, parse_time, parse_vmaf, vmaf_request,
};
use crate::types::media::Media;

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn reads_and_writes_times() {
    assert_eq!(parse_time("90"), Some(90.0));
    assert_eq!(parse_time(" 12.5 "), Some(12.5));
    assert_eq!(parse_time("1:05"), Some(65.0));
    assert_eq!(parse_time("01:02:03.5"), Some(3723.5));
    assert_eq!(parse_time("1:75"), None);
    assert_eq!(parse_time("1:75:00"), None);
    assert_eq!(parse_time("-3"), None);
    assert_eq!(parse_time("abc"), None);
    assert_eq!(parse_time(""), None);
    assert_eq!(format_time(65.0), "1:05");
    assert_eq!(format_time(3723.46), "1:02:03.5");
    assert_eq!(format_time(9.0), "0:09");
    assert_eq!(parse_time(&format_time(3723.5)), Some(3723.5));
}

#[test]
fn reads_ratios_and_colors() {
    assert!(close(parse_ratio("16/9").unwrap(), 16.0 / 9.0));
    assert!(close(parse_ratio("4 : 5").unwrap(), 0.8));
    assert_eq!(parse_ratio("0/9"), None);
    assert_eq!(parse_ratio("16"), None);
    assert_eq!(parse_ratio("1.5/1"), None);
    assert_eq!(parse_color("#ff8800").as_deref(), Some("FF8800"));
    assert_eq!(parse_color("FFF"), None);
}

#[test]
fn new_ids_differ() {
    let (a, b) = (new_id(), new_id());
    assert_eq!(a.len(), 22);
    assert_ne!(a, b);
}

#[test]
fn an_empty_form_converts_the_whole_video_as_it_is() {
    let form = ConvertForm::default();
    assert!(form.errors(Some(30.0)).is_empty());
    let request = form.request(Some(30.0));
    assert_eq!(request.format, RsVideoFormat::Mp4);
    assert_eq!(request.codec, None);
    assert!(request.intervals.is_empty());
    assert_eq!(request.overlay, None);
    assert_eq!(request.texts, None);
    assert_eq!(form.framing_label(), "Source frame");
    assert!(!form.has_framing());
}

#[test]
fn a_trim_makes_one_interval() {
    let mut form = ConvertForm {
        start: "0:10".into(),
        ..Default::default()
    };
    let request = form.request(Some(30.0));
    assert_eq!(request.intervals.len(), 1);
    assert_eq!(request.intervals[0].start, 10.0);
    assert_eq!(request.intervals[0].duration, Some(20.0));
    assert_eq!(form.trim_length(Some(30.0)), Some(20.0));

    form.end = "15.5".into();
    assert_eq!(form.request(Some(30.0)).intervals[0].duration, Some(5.5));
    assert!(form.errors(Some(30.0)).is_empty());

    form.end = "5".into();
    assert_eq!(
        form.errors(Some(30.0)),
        ["Trim end time must be later than the start time."]
    );
    form.end = "45".into();
    assert_eq!(
        form.errors(Some(30.0)),
        ["Trim end time must be within the source duration."]
    );
    assert_eq!(
        form.errors(None),
        ["Wait for the video duration before selecting a trim range."]
    );
    form.end = "x".into();
    assert_eq!(
        form.errors(Some(30.0)),
        ["Trim end must be a time, like 1:05 or 65."]
    );
}

#[test]
fn checks_numbers_like_the_web_app() {
    let form = ConvertForm {
        width: "0".into(),
        crop_height: "1.5".into(),
        framerate: "300".into(),
        crf: "64".into(),
        ratio: "wide".into(),
        ..Default::default()
    };
    assert_eq!(
        form.errors(Some(10.0)),
        [
            "Width must be a whole number between 1 and 16384.",
            "Crop height must be a whole number between 1 and 16384.",
            "Frame rate must be a whole number between 1 and 240.",
            "CRF must be a whole number between 0 and 63.",
            "Aspect ratio must use whole numbers from 1 to 65535, like 16/9.",
        ]
    );
}

#[test]
fn the_output_settings_go_in_the_request() {
    let form = ConvertForm {
        width: "1280".into(),
        crop_width: "1000".into(),
        crop_height: "600".into(),
        ratio: "16/9".into(),
        alignment: VideoAlignment::Right,
        format: RsVideoFormat::WebM,
        codec: Some(RsVideoCodec::AV1),
        crf: "30".into(),
        framerate: "24".into(),
        no_audio: true,
        ..Default::default()
    };
    let request = form.request(None);
    assert_eq!(request.width.as_deref(), Some("1280"));
    assert_eq!(request.height, None);
    assert_eq!(
        (request.crop_width, request.crop_height),
        (Some(1000), Some(600))
    );
    assert_eq!(request.aspect_ratio.as_deref(), Some("16/9"));
    assert_eq!(request.aspect_ratio_alignment, Some(VideoAlignment::Right));
    assert_eq!(request.format, RsVideoFormat::WebM);
    assert_eq!(request.codec, Some(RsVideoCodec::AV1));
    assert_eq!(request.crf, Some(30));
    assert_eq!(request.framerate, Some(24));
    assert!(request.no_audio);
    // The CRF goes only with a codec, as the web app shows it.
    let copied = ConvertForm {
        codec: None,
        ..form
    };
    assert_eq!(copied.request(None).crf, None);
}

#[test]
fn overlays_need_a_codec_and_go_in_the_request() {
    let mut form = ConvertForm::default();
    form.set_watermark(Some("logo"));
    assert_eq!(form.codec, Some(RsVideoCodec::H265));
    form.add_text(Some(20.0));
    form.add_text(Some(20.0));
    assert_eq!(form.texts[0].start, "0:00");
    assert_eq!(form.texts[0].end, "0:20");
    // The next one starts where the others end.
    assert_eq!(form.texts[1].start, "0:20");
    form.texts[1].start = "0:05".into();
    form.texts[1].text = "Hello".into();
    form.texts[1].color = "#ff0000".into();
    form.texts[1].margin = "12".into();
    form.texts[1].position = VideoOverlayPosition::TopCenter;
    assert!(form.errors(Some(20.0)).is_empty());

    let request = form.request(Some(20.0));
    let overlay = request.overlay.unwrap();
    assert_eq!(overlay.path, "logo");
    assert_eq!(overlay.position, VideoOverlayPosition::TopRight);
    assert_eq!((overlay.ratio, overlay.opacity), (0.3, 0.4));
    let texts = request.texts.unwrap();
    assert_eq!(texts.len(), 2);
    assert_eq!(texts[1].text, "Hello");
    assert_eq!(texts[1].font_color.as_deref(), Some("FF0000"));
    assert_eq!(texts[1].margin_horizontal, Some(12));
    assert_eq!(texts[1].margin_vertical, Some(12));
    assert_eq!((texts[1].start, texts[1].end), (Some(5), Some(20)));
    assert_eq!(texts[1].opacity, Some(0.8));
    assert_eq!(texts[1].position, VideoOverlayPosition::TopCenter);

    form.watermark.as_mut().unwrap().name.clear();
    form.texts[0].text = " ".into();
    form.texts[1].end = "0:30".into();
    assert_eq!(
        form.errors(Some(20.0)),
        [
            "Choose a watermark before converting.",
            "Text overlay 1 needs text.",
            "Text overlay 2 must end within the video duration.",
        ]
    );
    form.set_watermark(None);
    assert_eq!(form.watermark, None);
    // The codec stays as set.
    assert_eq!(form.codec, Some(RsVideoCodec::H265));
}

#[test]
fn a_text_shows_between_its_times() {
    let text = TextForm::new(2.0, 4.0);
    assert!(!text.shows_at(1.9));
    assert!(text.shows_at(2.0));
    assert!(!text.shows_at(4.0));
}

#[test]
fn frames_like_the_web_preview() {
    let source = (1920.0, 1080.0);
    let frame = |form: ConvertForm| form.frame(source);

    let full = frame(ConvertForm::default());
    assert_eq!(
        (full.left, full.top, full.width, full.height),
        (0.0, 0.0, 1.0, 1.0)
    );
    assert_eq!(full.output, source);

    // A square crop, centered whatever the alignment.
    let square = frame(ConvertForm {
        ratio: "1/1".into(),
        alignment: VideoAlignment::Left,
        ..Default::default()
    });
    assert!(close(square.width, 1080.0 / 1920.0));
    assert!(close(square.left, (1920.0 - 1080.0) / 2.0 / 1920.0));
    assert_eq!(square.output, (1080.0, 1080.0));

    // A portrait ratio on a landscape video, aligned right.
    let portrait = frame(ConvertForm {
        ratio: "9/16".into(),
        alignment: VideoAlignment::Right,
        ..Default::default()
    });
    let width = 1080.0 * 9.0 / 16.0;
    assert!(close(portrait.width, width / 1920.0));
    assert!(close(portrait.left, (1920.0 - width) / 1920.0));
    assert!(close(portrait.height, 1.0));

    // Resized to a width: the height follows; then a centered crop.
    let resized = frame(ConvertForm {
        width: "960".into(),
        crop_width: "480".into(),
        crop_height: "270".into(),
        ..Default::default()
    });
    assert_eq!(resized.output, (480.0, 270.0));
    assert!(close(resized.left, 0.25));
    assert!(close(resized.top, 0.25));
    assert!(close(resized.width, 0.5));

    // A crop larger than the frame is left out.
    let too_big = frame(ConvertForm {
        crop_width: "4000".into(),
        crop_height: "100".into(),
        ..Default::default()
    });
    assert_eq!(too_big.output, source);
}

#[test]
fn says_what_the_framing_does() {
    let label = |form: ConvertForm| form.framing_label();
    assert_eq!(
        label(ConvertForm {
            ratio: "16/9".into(),
            ..Default::default()
        }),
        "16/9 crop"
    );
    assert_eq!(
        label(ConvertForm {
            crop_width: "10".into(),
            ..Default::default()
        }),
        "Custom crop"
    );
    let mut resized = ConvertForm {
        height: "720".into(),
        ..Default::default()
    };
    assert_eq!(resized.framing_label(), "Resized output");
    assert!(resized.has_framing());
    resized.reset_framing();
    assert!(!resized.has_framing());
}

fn video(width: usize, height: usize, fps: f64) -> Media {
    Media {
        width: Some(width),
        height: Some(height),
        fps: Some(fps),
        ..Default::default()
    }
}

#[test]
fn one_click_qualities_keep_a_target_with_the_web_tables_crf_beside_it() {
    assert_eq!(
        Quality::ALL.map(Quality::vmaf),
        [95.0, 95.0, 90.0, 85.0],
        "same, same in AV1, good, phone"
    );
    assert_eq!(Quality::Phone.crf(&video(3840, 2160, 30.0)), 36);
    assert_eq!(Quality::Phone.crf(&video(1440, 2560, 30.0)), 34);
    assert_eq!(Quality::Phone.crf(&video(1920, 1080, 30.0)), 32);
    assert_eq!(Quality::Same.crf(&video(1280, 720, 30.0)), 24);

    let request = Quality::Good.request(&video(1920, 1080, 60.0));
    assert_eq!(request.codec, Some(RsVideoCodec::H265));
    assert_eq!(request.format, RsVideoFormat::Mp4);
    assert_eq!(request.vmaf, Some(90.0));
    // The CRF of a server that cannot measure the target.
    assert_eq!(request.crf, Some(26));
    let av1 = Quality::Av1Same.request(&video(3840, 2160, 30.0));
    assert_eq!(av1.codec, Some(RsVideoCodec::AV1));
    assert_eq!((av1.vmaf, av1.crf), (Some(95.0), Some(30)));
    // The picture is never changed: the server refuses a target beside it.
    assert_eq!(request.framerate, None);
    assert_eq!(request.width, None);
    assert_eq!(crf_request(20).crf, Some(20));
}

#[test]
fn presets_read_the_web_apps_json_and_fill_the_form() {
    let json = serde_json::json!([{
        "name": "Story",
        "plugin": "cloud",
        "preset": {
            "id": "old", "format": "webm", "codec": "AV1", "crf": 30, "noAudio": true,
            "aspectRatio": "9/16", "aspectRatioAlignment": "left",
            "intervals": [{"start": 2, "duration": 8}],
            "overlay": {"type": "watermark", "path": "logo", "position": "bottomLeft",
                        "ratio": 0.25, "opacity": 0.5},
            "texts": [{"text": "Hi", "fontColor": "FFFFFF", "shadowColor": "000000",
                       "fontSize": 40, "position": "center", "start": 1, "end": 3}]
        }
    }]);
    let presets: Vec<ConvertPreset> = serde_json::from_value(json).unwrap();
    let form = ConvertForm::from_preset(&presets[0], Some(10.0));
    assert_eq!(form.start, "0:02");
    assert_eq!(form.end, "0:10");
    assert_eq!(form.ratio, "9/16");
    assert_eq!(form.alignment, VideoAlignment::Left);
    assert_eq!(form.format, RsVideoFormat::WebM);
    assert_eq!(form.codec, Some(RsVideoCodec::AV1));
    assert_eq!(form.crf, "30");
    assert!(form.no_audio);
    assert_eq!(form.plugin.as_deref(), Some("cloud"));
    let watermark = form.watermark.clone().unwrap();
    assert_eq!((watermark.size, watermark.opacity), (25, 50));
    assert_eq!(watermark.position, VideoOverlayPosition::BottomLeft);
    assert_eq!(form.texts[0].font_size, "40");
    assert_eq!(form.texts[0].opacity, "80");
    assert!(form.errors(Some(10.0)).is_empty());

    // Saved again, it reads back the same, with a new id each time it is used.
    let saved = form.preset(" Story 2 ", Some(10.0));
    assert_eq!(saved.name, "Story 2");
    let again = ConvertForm::from_preset(&saved, Some(10.0));
    assert_eq!(again, form);
    assert_ne!(saved.request().id, saved.preset.id);
    let json = serde_json::to_value(&saved).unwrap();
    assert_eq!(json["preset"]["aspectRatio"], "9/16");
    assert_eq!(json["plugin"], "cloud");
}

#[test]
fn a_preset_of_unknown_settings_falls_back() {
    let preset = ConvertPreset {
        name: "Odd".into(),
        preset: VideoConvertRequest {
            format: RsVideoFormat::Avi,
            codec: Some(RsVideoCodec::XVID),
            ..Default::default()
        },
        plugin: None,
    };
    let form = ConvertForm::from_preset(&preset, None);
    assert_eq!(form.format, RsVideoFormat::Mp4);
    assert_eq!(form.codec, None);
}

#[test]
fn reads_and_writes_target_qualities() {
    assert_eq!(parse_vmaf(" 93 "), Some(93.0));
    assert_eq!(parse_vmaf("95.5"), Some(95.5));
    assert_eq!(parse_vmaf("100"), Some(100.0));
    assert_eq!(parse_vmaf("0"), None);
    assert_eq!(parse_vmaf("-5"), None);
    assert_eq!(parse_vmaf("100.1"), None);
    assert_eq!(parse_vmaf("NaN"), None);
    assert_eq!(parse_vmaf(""), None);
    assert_eq!(format_vmaf(DEFAULT_VMAF), "93");
    assert_eq!(format_vmaf(95.5), "95.5");
}

#[test]
fn a_one_click_automatic_conversion_keeps_a_target() {
    let request = vmaf_request(DEFAULT_VMAF);
    assert_eq!(request.codec, Some(RsVideoCodec::H265));
    assert_eq!(request.format, RsVideoFormat::Mp4);
    assert_eq!(request.vmaf, Some(93.0));
    assert_eq!(request.crf, None);
    assert_eq!(crf_request(20).vmaf, None);
}

#[test]
fn the_form_keeps_a_fixed_quality_unless_told() {
    let form = ConvertForm::default();
    assert_eq!(form.quality_mode, QualityMode::Fixed);
    assert_eq!(form.vmaf, "93");
    assert!(form.automatic_available());
    assert_eq!(QualityMode::default(), QualityMode::Fixed);
    assert_eq!(QualityMode::Automatic.label(), "Automatic");
    assert_eq!(QualityMode::Fixed.label(), "Fixed quality");
}

#[test]
fn automatic_quality_sends_a_target_and_no_crf() {
    let mut form = ConvertForm {
        crf: "28".into(),
        no_audio: true,
        format: RsVideoFormat::Mkv,
        ..Default::default()
    };
    // It needs a codec: HEVC when it copied the source's.
    form.set_quality_mode(QualityMode::Automatic);
    assert_eq!(form.codec, Some(RsVideoCodec::H265));
    assert!(form.errors(Some(30.0)).is_empty());
    let request = form.request(Some(30.0));
    assert_eq!(request.vmaf, Some(93.0));
    assert_eq!(request.crf, None);
    assert_eq!(request.format, RsVideoFormat::Mkv);
    assert!(request.no_audio);

    // A codec chosen stays.
    form.codec = Some(RsVideoCodec::AV1);
    form.set_quality_mode(QualityMode::Automatic);
    assert_eq!(form.codec, Some(RsVideoCodec::AV1));

    // The hidden CRF is not checked; the target is.
    form.crf = "99".into();
    form.vmaf = "101".into();
    assert_eq!(
        form.errors(Some(30.0)),
        ["Target quality must be a number above 0, up to 100."]
    );
    form.vmaf = "95.5".into();
    assert!(form.errors(Some(30.0)).is_empty());
    assert_eq!(form.request(Some(30.0)).vmaf, Some(95.5));

    // Copying the source's codec measures nothing.
    form.codec = None;
    assert_eq!(
        form.errors(Some(30.0)),
        ["Automatic quality needs a codec: H.264, HEVC or AV1."]
    );
    assert_eq!(form.request(Some(30.0)).vmaf, None);

    // Back to a fixed quality: the CRF and no target; the target typed is not checked.
    form.codec = Some(RsVideoCodec::H264);
    form.crf = "30".into();
    form.vmaf = "x".into();
    form.set_quality_mode(QualityMode::Fixed);
    assert!(form.errors(Some(30.0)).is_empty());
    let request = form.request(Some(30.0));
    assert_eq!(request.crf, Some(30));
    assert_eq!(request.vmaf, None);
}

#[test]
fn automatic_quality_is_only_for_a_plain_re_encode() {
    let plain = ConvertForm {
        quality_mode: QualityMode::Automatic,
        codec: Some(RsVideoCodec::H265),
        ..Default::default()
    };
    let refused = |form: ConvertForm, reason: &str| {
        assert!(!form.automatic_available());
        assert_eq!(form.automatic_unavailable(), Some(reason));
        assert_eq!(form.errors(Some(30.0)), [reason]);
    };
    // By a plugin too: the server measures before it hands the video over.
    let by_plugin = ConvertForm {
        plugin: Some("cloud".into()),
        ..plain.clone()
    };
    assert!(by_plugin.errors(Some(30.0)).is_empty());
    assert_eq!(by_plugin.request(Some(30.0)).vmaf, Some(93.0));
    refused(
        ConvertForm {
            end: "0:10".into(),
            ..plain.clone()
        },
        "Automatic quality can't be used with a trim.",
    );
    for framing in [
        ConvertForm {
            width: "1280".into(),
            ..plain.clone()
        },
        ConvertForm {
            crop_height: "600".into(),
            crop_width: "600".into(),
            ..plain.clone()
        },
        ConvertForm {
            ratio: "1/1".into(),
            ..plain.clone()
        },
    ] {
        refused(
            framing,
            "Automatic quality can't be used with a resize, crop or aspect ratio.",
        );
    }
    refused(
        ConvertForm {
            framerate: "30".into(),
            ..plain.clone()
        },
        "Automatic quality can't be used with a frame rate change.",
    );
    let mut watermarked = plain.clone();
    watermarked.set_watermark(Some("logo"));
    refused(
        watermarked,
        "Automatic quality can't be used with a watermark or texts.",
    );
    let mut texted = plain.clone();
    texted.add_text(Some(30.0));
    refused(
        texted,
        "Automatic quality can't be used with a watermark or texts.",
    );
    // A fixed quality has none of these limits.
    let fixed = ConvertForm {
        quality_mode: QualityMode::Fixed,
        plugin: Some("cloud".into()),
        width: "1280".into(),
        ..plain
    };
    assert!(fixed.errors(Some(30.0)).is_empty());
}

#[test]
fn presets_keep_the_quality_mode() {
    let form = ConvertForm {
        quality_mode: QualityMode::Automatic,
        codec: Some(RsVideoCodec::H265),
        vmaf: "95".into(),
        ..Default::default()
    };
    let saved = form.preset("Archive", None);
    let json = serde_json::to_value(&saved).unwrap();
    assert_eq!(json["preset"]["vmaf"], 95.0);
    assert!(json["preset"].get("crf").is_none_or(|crf| crf.is_null()));
    let again = ConvertForm::from_preset(&saved, None);
    assert_eq!(again.quality_mode, QualityMode::Automatic);
    assert_eq!(again.vmaf, "95");
    assert_eq!(saved.request().vmaf, Some(95.0));

    // A preset saved before targets existed is a fixed quality, with the default target
    // ready if the user switches.
    let old: ConvertPreset = serde_json::from_value(serde_json::json!({
        "name": "Old", "preset": {"id": "a", "format": "mp4", "codec": "H265", "crf": 26}
    }))
    .unwrap();
    let form = ConvertForm::from_preset(&old, None);
    assert_eq!(form.quality_mode, QualityMode::Fixed);
    assert_eq!(form.crf, "26");
    assert_eq!(form.vmaf, "93");
}

#[test]
fn a_least_saving_and_denoising_go_in_the_request() {
    assert_eq!(parse_min_gain(""), Some(None));
    assert_eq!(parse_min_gain(" 15 "), Some(Some(15.0)));
    assert_eq!(parse_min_gain("12.5%"), Some(Some(12.5)));
    assert_eq!(parse_min_gain("101"), None);
    assert_eq!(parse_min_gain("-1"), None);
    assert_eq!(parse_min_gain("much"), None);
    assert_eq!(denoise_label(None), "Off");
    assert_eq!(denoise_label(Some(VideoDenoise::Medium)), "Medium");
    assert_eq!(gain_text(63.4), "63% smaller");
    assert_eq!(gain_text(-2.6), "3% larger");
    assert_eq!(gain_text(0.2), "same size");

    let mut form = ConvertForm::default();
    assert_eq!(form.request(None).min_gain, None);
    form.min_gain = "15".into();
    // Denoising re-encodes: HEVC when it copied the source's.
    form.set_denoise(Some(VideoDenoise::Light));
    assert_eq!(form.codec, Some(RsVideoCodec::H265));
    // It goes with an automatic quality.
    form.set_quality_mode(QualityMode::Automatic);
    assert!(form.automatic_available());
    assert!(form.errors(Some(30.0)).is_empty());
    let request = form.request(Some(30.0));
    assert_eq!(request.min_gain, Some(15.0));
    assert_eq!(request.denoise, Some(VideoDenoise::Light));

    // Back from a preset.
    let preset = form.preset("Small", Some(30.0));
    let again = ConvertForm::from_preset(&preset, Some(30.0));
    assert_eq!(again.min_gain, "15");
    assert_eq!(again.denoise, Some(VideoDenoise::Light));

    form.min_gain = "200".into();
    form.codec = None;
    assert_eq!(
        form.errors(Some(30.0)),
        [
            "Automatic quality needs a codec: H.264, HEVC or AV1.",
            "Least saving must be a number from 0 to 100.",
            "Denoising needs a codec: H.264, HEVC or AV1.",
        ]
    );
    assert_eq!(form.request(Some(30.0)).denoise, None);
}

#[cfg(feature = "sqlite")]
mod conversions {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::super::{ConversionStatus, Conversions, Quality};
    use crate::Error;
    use crate::app::ServerCopy;
    use crate::mirror::MirrorOptions;
    use crate::mirror::tests::{FakeServer, TempDir, sample_library, server_api, until};
    use crate::transport::{Method, Response};
    use crate::types::media::Media;

    fn answer(value: serde_json::Value) -> Option<crate::Result<Response>> {
        Some(Ok(crate::test_support::FakeTransport::json(value)))
    }

    #[tokio::test]
    async fn follows_conversions_from_the_server() {
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("lib")]);
        *fake.plugins.lock().unwrap() = Some(Arc::new(|request| {
            match (&request.method, request.path.as_str()) {
                (Method::Get, "/libraries/lib/plugins/videoconvert/jobs") => answer(json!([{
                    "id": "job", "pluginId": "cloud", "libraryId": "lib", "mediaId": "m1",
                    "filename": "other.mp4", "request": {"id": "job", "format": "mp4"},
                    "status": "processing", "pluginJobId": "x", "progress": 0.25,
                    "convertedId": null, "error": null, "requestedBy": null,
                    "modified": 2, "added": 1
                }])),
                (Method::Post, "/libraries/lib/medias/m2/convert") => answer(json!({})),
                (Method::Delete, "/libraries/lib/plugins/videoconvert/jobs/job") => {
                    answer(json!({"removed": true}))
                }
                (Method::Delete, "/libraries/lib/medias/convert/job") => {
                    answer(json!({"canceled": true}))
                }
                _ => None,
            }
        }));
        let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap();
        let server = Arc::clone(&fake);
        copy.connect(async move { Ok::<_, Error>(server_api(server)) });
        until("connected", async || fake.has_event_stream()).await;

        let told = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&told);
        let conversions = Conversions::open(copy.clone(), move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        // The plugins' jobs are read at once.
        until("jobs read", async || conversions.list().len() == 1).await;
        let job = &conversions.list()[0];
        assert!(job.plugin);
        assert_eq!(job.status, ConversionStatus::Converting);
        assert_eq!(job.status_text(), "Converting · 25%");

        // One started here is listed at once under its own name.
        let media = Media {
            id: "m2".into(),
            name: "Holiday.MOV".into(),
            width: Some(1920),
            height: Some(1080),
            ..Default::default()
        };
        let request = Quality::Phone.request(&media);
        let id = request.id.clone();
        conversions
            .convert("lib", &media, request, None)
            .await
            .unwrap();
        let mine = conversions.list()[1].clone();
        assert_eq!(mine.filename, "Holiday.mp4");
        assert_eq!(mine.status, ConversionStatus::Queued);
        assert_eq!(conversions.active(), 2);

        // The server's events move it on; its name stays ours.
        let progress = |percent: f64, status: &str, done: bool, converted: Option<&str>| {
            json!({"library": "lib", "progress": {
                "id": id, "filename": "x.mp4", "convertedId": converted, "done": done,
                "percent": percent, "status": status, "remainingSecondes": 200,
                "request": null
            }})
        };
        // Each step says its name.
        fake.send_event(
            "convert_progress",
            "convertProgress",
            progress(0.12, "downloading", false, None),
        );
        until("downloading", async || {
            conversions.list()[1].progress == 0.12
        })
        .await;
        let mine = conversions.list()[1].clone();
        assert_eq!(mine.status, ConversionStatus::Downloading);
        assert_eq!(mine.status_text(), "Downloading · 12% · 3:20 left");

        // The quality measured before converting (a VMAF target).
        fake.send_event(
            "convert_progress",
            "convertProgress",
            json!({"library": "lib", "progress": {
                "id": id, "filename": "x.mp4", "done": false, "percent": 0.3,
                "status": "processing", "measuring": true
            }}),
        );
        until("measuring", async || conversions.list()[1].progress == 0.3).await;
        let mine = conversions.list()[1].clone();
        assert_eq!(mine.status, ConversionStatus::Measuring);
        assert_eq!(mine.status_text(), "Measuring quality · 30%");

        fake.send_event(
            "convert_progress",
            "convertProgress",
            progress(0.5, "processing", false, None),
        );
        until("progress", async || conversions.list()[1].progress == 0.5).await;
        let mine = conversions.list()[1].clone();
        assert_eq!(mine.filename, "Holiday.mp4");
        assert_eq!(mine.media.as_deref(), Some("m2"));
        assert_eq!(mine.status_text(), "Converting · 50% · 3:20 left");
        assert!(mine.request.is_some());
        assert_eq!(conversions.progress(), Some((0.25 + 0.5) / 2.0));

        fake.send_event(
            "convert_progress",
            "convertProgress",
            progress(1.0, "completed", true, Some("new")),
        );
        until("done", async || conversions.list()[1].status.ended()).await;
        let mine = conversions.list()[1].clone();
        assert_eq!(mine.converted.as_deref(), Some("new"));
        assert_eq!(mine.status_text(), "Done");
        assert_eq!(conversions.active(), 1);
        assert!(told.load(Ordering::SeqCst) > 0);

        // Clearing removes the ended ones.
        conversions.clear_ended().await.unwrap();
        assert_eq!(conversions.list().len(), 1);
        // One under way is cancelled on the server, and stays, canceled.
        conversions.remove("job").await.unwrap();
        assert_eq!(conversions.list()[0].status, ConversionStatus::Canceled);
        assert!(
            (fake.requests().iter()).any(
                |r| r.method == Method::Delete && r.path == "/libraries/lib/medias/convert/job"
            )
        );
        // Removed then, a plugin's job is removed on the server.
        conversions.remove("job").await.unwrap();
        assert!(conversions.list().is_empty());
        assert!(
            (fake.requests().iter())
                .any(|r| r.method == Method::Delete && r.path.ends_with("/jobs/job"))
        );
    }

    #[tokio::test]
    async fn a_failed_plugin_job_says_why() {
        use std::sync::atomic::AtomicBool;

        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("lib")]);
        let failed = Arc::new(AtomicBool::new(false));
        let refused = Arc::clone(&failed);
        *fake.plugins.lock().unwrap() = Some(Arc::new(move |request| {
            match (&request.method, request.path.as_str()) {
                (Method::Get, "/libraries/lib/plugins/videoconvert/jobs") => {
                    let failed = refused.load(Ordering::SeqCst);
                    answer(json!([{
                        "id": "job", "pluginId": "cloud", "libraryId": "lib", "mediaId": "m1",
                        "filename": "other.mp4", "request": {"id": "job", "format": "mp4"},
                        "status": if failed { "failed" } else { "queued" },
                        "pluginJobId": null, "progress": 0.0, "convertedId": null,
                        "error": failed.then_some("This converter cannot trim"),
                        "requestedBy": null, "modified": 2, "added": 1
                    }]))
                }
                _ => None,
            }
        }));
        let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap();
        let server = Arc::clone(&fake);
        copy.connect(async move { Ok::<_, Error>(server_api(server)) });
        until("connected", async || fake.has_event_stream()).await;
        let conversions = Conversions::open(copy.clone(), || {});
        until("jobs read", async || conversions.list().len() == 1).await;

        // The server refuses it: its event says no more than failed.
        failed.store(true, Ordering::SeqCst);
        fake.send_event(
            "convert_progress",
            "convertProgress",
            json!({"library": "lib", "progress": {
                "id": "job", "filename": "other.mp4", "convertedId": null, "done": true,
                "percent": 0.0, "status": "failed", "remainingSecondes": null, "request": null
            }}),
        );
        until("why", async || conversions.list()[0].error.is_some()).await;
        let job = &conversions.list()[0];
        assert_eq!(job.status_text(), "Failed: This converter cannot trim");
    }

    #[test]
    fn the_end_tells_what_it_saved() {
        let mut conversion = super::super::Conversion {
            id: "c".into(),
            library: "lib".into(),
            media: None,
            filename: "x.mp4".into(),
            status: ConversionStatus::Done,
            progress: 1.0,
            remaining: None,
            converted: Some("new".into()),
            error: None,
            gain: Some(63.4),
            request: None,
            plugin: false,
        };
        assert_eq!(conversion.status_text(), "Done · 63% smaller");
        assert!(!conversion.kept_source());
        // Saving less than the request's least saving: only the source kept.
        conversion.status = ConversionStatus::Canceled;
        conversion.converted = None;
        conversion.gain = Some(6.2);
        assert!(conversion.kept_source());
        assert_eq!(conversion.status_text(), "Original kept · only 6% smaller");
        conversion.gain = None;
        assert_eq!(conversion.status_text(), "Canceled");
        conversion.status = ConversionStatus::Done;
        assert_eq!(conversion.status_text(), "Done");
    }
}
