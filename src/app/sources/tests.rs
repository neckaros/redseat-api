//! The gallery's rules (`source-ranking.test.ts`, `source-selection.test.ts`) and how
//! a search's events group.

use rs_plugin_common_interfaces::lookup::{RsLookupMatchType, SseLookupSearchEvent};
use rs_plugin_common_interfaces::request::{RsGroupDownload, RsRequest, RsRequestFiles};
use rs_plugin_common_interfaces::video::{RsAudio, RsResolution};

use super::{
    AudioChoice, AudioTier, Found, PreviewKind, QualityOrder, SourceAction, SourcesView,
    VideoChoice, VideoTier, apply as apply_found, audio_tiers, best_file, display_name,
    file_episode, link_host, pack_for, player_opens, preview_kind, sort_files, source_label,
    video_tier, web_link,
};
use crate::app::sources::SourceTarget;

/// Adds a search event to `view`, what its results were found as left out.
fn apply(view: &mut SourcesView, event: SseLookupSearchEvent) {
    let _ = apply_found(view, &mut Found::default(), event);
}

fn request(filename: &str) -> RsRequest {
    RsRequest {
        url: format!("https://source.test/{filename}"),
        filename: Some(filename.to_owned()),
        ..Default::default()
    }
}

fn file(name: &str, size: u64) -> RsRequestFiles {
    RsRequestFiles {
        name: name.to_owned(),
        size,
        ..Default::default()
    }
}

fn event(source: &str, requests: Vec<RsRequest>, next: Option<&str>) -> SseLookupSearchEvent {
    let downloads = (requests.into_iter())
        .map(|request| RsGroupDownload {
            requests: vec![request],
            ..Default::default()
        })
        .collect();
    SseLookupSearchEvent::new(
        source.to_owned(),
        source.to_owned(),
        downloads,
        next.map(str::to_owned),
    )
}

#[test]
fn reads_the_video_class_from_the_metadata_and_the_name() {
    let tier = |name: &str| video_tier(&request(name));
    assert_eq!(tier("Movie.2160p.DV.HDR.WEB.mkv"), VideoTier::DolbyVision4k);
    assert_eq!(tier("Movie.2160p.HDR10.WEB.mkv"), VideoTier::Hdr4k);
    assert_eq!(
        tier("Movie.UHD.BluRay.2160p.REMUX.DV.mkv"),
        VideoTier::Remux4k
    );
    assert_eq!(
        tier("Movie.1080p.BluRay.REMUX.AVC.mkv"),
        VideoTier::Remux1080p
    );
    assert_eq!(tier("Movie.2160p.WEB.H265.mkv"), VideoTier::Uhd4k);
    assert_eq!(tier("Movie 1080p WEB.mkv"), VideoTier::Fhd1080p);
    assert_eq!(tier("Movie.720p.HDTV.mkv"), VideoTier::Hd720p);
    assert_eq!(tier("Movie.DVDRip.avi"), VideoTier::Sd);
    assert_eq!(tier("Movie.mkv"), VideoTier::Unknown);
    let declared = RsRequest {
        resolution: Some(RsResolution::UHD),
        ..request("Movie.mkv")
    };
    assert_eq!(video_tier(&declared), VideoTier::Uhd4k);
}

#[test]
fn reads_every_audio_class() {
    use AudioTier::*;
    let tiers = |name: &str| audio_tiers(&request(name));
    assert_eq!(tiers("Movie.2160p.TrueHD.Atmos.7.1.mkv"), [Atmos, TrueHd]);
    assert_eq!(tiers("Movie.DTS-HD.MA.5.1.mkv"), [DtsHd, Dts]);
    assert_eq!(tiers("Movie.DTS-X.mkv"), [DtsX, Dts]);
    assert_eq!(tiers("Movie.EAC3.5.1.mkv"), [DolbyDigitalPlus]);
    assert_eq!(tiers("Movie.DDP5.1.mkv"), [DolbyDigitalPlus]);
    assert_eq!(tiers("Movie.DD5.1.mkv"), [DolbyDigital]);
    assert_eq!(tiers("Movie.AAC.mkv"), [Aac]);
    assert_eq!(tiers("Movie.mkv"), [Other]);
    let declared = RsRequest {
        audio: Some(vec![RsAudio::AC351]),
        ..request("Movie.mkv")
    };
    assert_eq!(audio_tiers(&declared), [DolbyDigital]);
}

#[test]
fn ranks_by_video_then_audio_then_cached_channels_and_size() {
    let mut view = SourcesView::default();
    let sized = |name: &str, size: u64| RsRequest {
        size: Some(size),
        ..request(name)
    };
    apply(
        &mut view,
        event(
            "jackett_lookup",
            vec![
                sized("Show.1080p.WEB.EAC3.5.1.mkv", 1),
                request("Show.2160p.WEB.DDP5.1.mkv"),
                request("Show.2160p.DV.WEB.DDP5.1.mkv"),
                request("Show.2160p.DV.WEB.DDP5.1.Atmos.mkv"),
                sized("Show.1080p.WEB.EAC3.5.1.bigger.mkv", 2),
                RsRequest {
                    instant: Some(true),
                    ..sized("Show.1080p.WEB.EAC3.5.1.cached.mkv", 1)
                },
                request("Show.720p.WEB.AAC.mkv"),
            ],
            None,
        ),
    );
    let ranked: Vec<&str> = view.ranked().iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        ranked,
        [
            "Show.2160p.DV.WEB.DDP5.1.Atmos.mkv",
            "Show.2160p.DV.WEB.DDP5.1.mkv",
            "Show.2160p.WEB.DDP5.1.mkv",
            "Show.1080p.WEB.EAC3.5.1.cached.mkv",
            "Show.1080p.WEB.EAC3.5.1.bigger.mkv",
            "Show.1080p.WEB.EAC3.5.1.mkv",
            "Show.720p.WEB.AAC.mkv",
        ]
    );
    let best = view.result(view.best.as_deref().unwrap()).unwrap();
    assert_eq!(best.name, "Show.2160p.DV.WEB.DDP5.1.Atmos.mkv");
    assert_eq!(best.quality, "4K Dolby Vision · Dolby Atmos");
    assert_eq!(best.label, "4K Dolby Vision · Dolby Atmos · 5.1");
    assert_eq!(best.badges, ["4K", "Dolby Vision", "Atmos", "5.1"]);
    assert_eq!(
        (best.video, best.audio, best.channels, best.size),
        (VideoTier::DolbyVision4k, AudioTier::Atmos, 6, None)
    );
    let cached = view.ranked()[3];
    assert!(cached.instant);
    assert_eq!(cached.quality, "1080p · Dolby Digital Plus");
    assert_eq!(cached.label, "1080p · Dolby Digital Plus · 5.1");
    assert_eq!(cached.size, Some(1));
    assert_eq!(cached.details, "1 bytes");
    assert_eq!(view.groups[0].name, "Jackett Lookup");
    assert_eq!(view.summary, "7 results from 1 source");
}

/// A quality order of these classes, in order, each on or off.
fn order(video: &[(VideoTier, bool)], audio: &[(AudioTier, bool)]) -> QualityOrder {
    QualityOrder {
        video: (video.iter())
            .map(|&(tier, enabled)| VideoChoice { tier, enabled })
            .collect(),
        audio: (audio.iter())
            .map(|&(tier, enabled)| AudioChoice { tier, enabled })
            .collect(),
    }
}

#[test]
fn the_default_quality_order_is_the_gallery_s_every_class_on() {
    let default = QualityOrder::default();
    assert_eq!(SourcesView::default().quality, default);
    let video: Vec<_> = default.video.iter().map(|c| (c.tier, c.enabled)).collect();
    let expected: Vec<_> = VideoTier::DEFAULT_ORDER.map(|t| (t, true)).into();
    assert_eq!(video, expected);
    assert_eq!(
        default.video[4].tier,
        VideoTier::Remux4k,
        "disc copies after 1080p"
    );
    let audio: Vec<_> = default.audio.iter().map(|c| c.tier).collect();
    let mut by_enum = audio.clone();
    by_enum.sort();
    assert_eq!(audio, by_enum, "the audio classes in their own order");
    assert!(default.audio.iter().all(|c| c.enabled));
    // Today's order, spelled out, ranks as the default.
    let spelled = order(
        &VideoTier::DEFAULT_ORDER.map(|t| (t, true)),
        &AudioTier::DEFAULT_ORDER.map(|t| (t, true)),
    );
    assert_eq!(spelled, default);
}

#[test]
fn a_custom_quality_order_ranks_by_the_viewers_classes() {
    use AudioTier::*;
    use VideoTier::*;
    let found = || {
        event(
            "a",
            vec![
                request("Show.2160p.DV.WEB.TrueHD.Atmos.mkv"),
                request("Show.1080p.WEB.DDP5.1.mkv"),
                request("Show.720p.WEB.DTS.mkv"),
                request("Show.720p.WEB.AAC.mkv"),
            ],
            None,
        )
    };
    let names = |view: &SourcesView| -> Vec<String> {
        (view.ranked().iter()).map(|r| r.name.clone()).collect()
    };
    let mut view = SourcesView::default();
    apply(&mut view, found());
    assert_eq!(
        names(&view),
        [
            "Show.2160p.DV.WEB.TrueHD.Atmos.mkv",
            "Show.1080p.WEB.DDP5.1.mkv",
            "Show.720p.WEB.DTS.mkv",
            "Show.720p.WEB.AAC.mkv",
        ],
        "the default"
    );

    // 720p first, then 1080p; the classes not listed after them, in the default
    // order. AAC first; Atmos off, but the DV source also has TrueHD. A class listed
    // twice counts where it comes first.
    let mut view = SourcesView {
        quality: order(
            &[(Hd720p, true), (Fhd1080p, true), (Hd720p, false)],
            &[(Aac, true), (TrueHd, true), (Atmos, false)],
        ),
        ..Default::default()
    };
    apply(&mut view, found());
    assert_eq!(
        names(&view),
        [
            "Show.720p.WEB.AAC.mkv",
            "Show.720p.WEB.DTS.mkv",
            "Show.1080p.WEB.DDP5.1.mkv",
            "Show.2160p.DV.WEB.TrueHD.Atmos.mkv",
        ]
    );
    let best = view.result(view.best.as_deref().unwrap()).unwrap();
    assert_eq!(best.name, "Show.720p.WEB.AAC.mkv");
    assert_eq!(best.audio_tiers, [Aac]);
    let dv = view.ranked()[3];
    assert_eq!(dv.audio_tiers, [Atmos, TrueHd]);
    assert_eq!(dv.audio, Atmos, "its best audio in the default order");
}

#[test]
fn a_class_turned_off_is_left_out_of_the_ranking_not_of_the_groups() {
    use AudioTier::*;
    use VideoTier::*;
    let mut view = SourcesView {
        quality: order(
            &[(DolbyVision4k, false)],
            &[(Atmos, false), (TrueHd, false)],
        ),
        ..Default::default()
    };
    apply(
        &mut view,
        event(
            "a",
            vec![
                request("Show.2160p.DV.WEB.DDP5.1.mkv"),
                // Every audio class it has is off.
                request("Show.2160p.HDR.TrueHD.Atmos.mkv"),
                request("Show.1080p.WEB.TrueHD.DTS.mkv"),
                request("Show.720p.WEB.mkv"),
            ],
            None,
        ),
    );
    let ranked: Vec<&str> = view.ranked().iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        ranked,
        ["Show.1080p.WEB.TrueHD.DTS.mkv", "Show.720p.WEB.mkv"]
    );
    assert_eq!(view.groups[0].results.len(), 4, "the groups show them all");
    assert_eq!(
        view.result(view.best.as_deref().unwrap()).unwrap().name,
        "Show.1080p.WEB.TrueHD.DTS.mkv"
    );
    let off = &view.groups[0].results[0];
    assert!(!view.quality.ranks(off));
    assert_eq!(view.quality.video_rank(DolbyVision4k), None);
    assert_eq!(
        view.quality.video_rank(Hdr4k),
        Some(2),
        "not listed: after the one listed, at its default place"
    );
}

#[test]
fn counts_channels_declared_on_the_file() {
    let mut view = SourcesView::default();
    let stereo = RsRequest {
        size: Some(2),
        audio: Some(vec![RsAudio::Custom("DDP2.0".into())]),
        ..request("Show.1080p.WEB.DDP.mkv")
    };
    let surround = RsRequest {
        size: Some(1),
        files: Some(vec![RsRequestFiles {
            audio: Some(vec![RsAudio::DDP51]),
            ..file("a.mkv", 1)
        }]),
        ..request("Show.1080p.WEB.DDP.surround.mkv")
    };
    apply(&mut view, event("a", vec![stereo, surround], None));
    let ranked: Vec<&str> = view.ranked().iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        ranked,
        ["Show.1080p.WEB.DDP.surround.mkv", "Show.1080p.WEB.DDP.mkv"]
    );
}

#[test]
fn groups_by_source_as_they_answer_and_pages_one() {
    let mut view = SourcesView::default();
    apply(
        &mut view,
        event("b", vec![request("x.1080p.mkv")], Some("2")),
    );
    apply(&mut view, event("a", vec![request("y.720p.mkv")], None));
    // An empty source shows nothing.
    apply(&mut view, event("c", vec![], None));
    let names: Vec<&str> = view.groups.iter().map(|g| g.source_id.as_str()).collect();
    assert_eq!(names, ["b", "a"]);
    assert!(view.groups[0].has_more && !view.groups[1].has_more);
    // Its next page, with a result already shown left out.
    apply(
        &mut view,
        event(
            "b",
            vec![request("x.1080p.mkv"), request("z.2160p.mkv")],
            None,
        ),
    );
    let b: Vec<&str> = view.groups[0]
        .results
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(b, ["x.1080p.mkv", "z.2160p.mkv"]);
    assert!(!view.groups[0].has_more);
    assert_eq!(view.summary, "3 results from 2 sources");
    assert_eq!(
        view.result(view.best.as_deref().unwrap()).unwrap().name,
        "z.2160p.mkv"
    );
}

#[test]
fn reads_an_older_servers_results_and_packs() {
    let mut view = SourcesView::default();
    // Results only, one request each.
    let mut older = event("old", vec![request("a.mkv")], None);
    older.downloads.clear();
    older.results[0].match_type = Some(RsLookupMatchType::ExactId);
    apply(&mut view, older);
    assert!(view.groups[0].results[0].exact);

    let pack = RsGroupDownload {
        group: true,
        group_filename: Some("Season 1".into()),
        requests: vec![
            RsRequest {
                size: Some(1024 * 1024),
                ..request("S01E01.mkv")
            },
            RsRequest {
                size: Some(1024 * 1024),
                ..request("S01E02.mkv")
            },
        ],
        ..Default::default()
    };
    apply(
        &mut view,
        SseLookupSearchEvent::new("p".into(), "p".into(), vec![pack], None),
    );
    assert_eq!(view.groups[0].results[0].label, "Unknown quality");
    let pack = &view.groups[1].results[0];
    assert!(pack.pack);
    assert_eq!(
        (pack.name.as_str(), pack.details.as_str()),
        ("Season 1", "2.0 MB · 2 files")
    );
    assert_eq!(pack.pack_files, ["S01E01.mkv", "S01E02.mkv"]);
    assert_eq!(pack.size, Some(2 * 1024 * 1024));
    assert_eq!(pack.action, SourceAction::Idle);
    // Packs are never the best: they are added whole.
    assert_eq!(view.ranked().len(), 1);
}

#[test]
fn names_a_source_and_its_result() {
    assert_eq!(source_label("jackett_lookup"), "Jackett Lookup");
    assert_eq!(source_label("Twitter (gallery-dl)"), "Twitter (gallery-dl)");
    // A post's page, not its file; a magnet is no page.
    let post = RsRequest {
        url: "https://cdn.site.example/a.jpg".into(),
        origin_url: Some("https://site.example/post/1".into()),
        ..Default::default()
    };
    assert_eq!(
        web_link(&post).as_deref(),
        Some("https://site.example/post/1")
    );
    let magnet = RsRequest {
        url: "magnet:?xt=urn:btih:0".into(),
        ..Default::default()
    };
    assert_eq!(web_link(&magnet), None);
    // Where its file is, not its post's page: `www.` aside, never a magnet's.
    assert_eq!(link_host(&post).as_deref(), Some("cdn.site.example"));
    let page = RsRequest {
        url: " https://WWW.Files.example/f/a1 ".into(),
        origin_url: Some("https://forum.example/posts/1".into()),
        ..Default::default()
    };
    assert_eq!(link_host(&page).as_deref(), Some("files.example"));
    assert_eq!(link_host(&magnet), None);
    assert_eq!(display_name(&request("a.mkv")), "a.mkv");
    let from_files = RsRequest {
        url: "https://x.test/".into(),
        files: Some(vec![file("b.mkv", 1)]),
        ..Default::default()
    };
    assert_eq!(display_name(&from_files), "b.mkv");
    let from_url = RsRequest {
        url: "https://x.test/c.mkv".into(),
        ..Default::default()
    };
    assert_eq!(display_name(&from_url), "c.mkv");
}

#[test]
fn picks_the_episodes_file_or_a_movies_main_video() {
    let files = vec![
        file("Show.S01E01.mkv", 10),
        file("Show.S01E02.mkv", 5),
        file("sample.mkv", 1),
        RsRequestFiles {
            mime: Some("image/jpeg".into()),
            ..file("cover.jpg", 100)
        },
    ];
    let episode = |number| SourceTarget::Episode {
        serie: "s".into(),
        season: 1,
        number,
    };
    assert_eq!(
        best_file(&files, &episode(2)).as_deref(),
        Some("Show.S01E02.mkv")
    );
    assert_eq!(best_file(&files, &episode(3)), None);
    let movie = SourceTarget::Movie("m".into());
    assert_eq!(
        best_file(&files, &movie).as_deref(),
        Some("Show.S01E01.mkv")
    );
    // The list to choose from: the episode's first, then videos by size.
    let sorted: Vec<(String, bool)> = (sort_files(&files, &episode(2)).into_iter())
        .map(|f| (f.name, f.matches))
        .collect();
    assert_eq!(
        sorted,
        [
            ("Show.S01E02.mkv".to_owned(), true),
            ("Show.S01E01.mkv".to_owned(), false),
            ("sample.mkv".to_owned(), false),
            ("cover.jpg".to_owned(), false),
        ]
    );
}

#[test]
fn an_episodes_subtitle_alone_is_not_picked() {
    let files = vec![file("Show.S01E02.srt", 50), file("episode.mkv", 10)];
    let episode = SourceTarget::Episode {
        serie: "s".into(),
        season: 1,
        number: 2,
    };
    assert_eq!(best_file(&files, &episode), None);
    let sorted: Vec<(String, bool)> = (sort_files(&files, &episode).into_iter())
        .map(|f| (f.name, f.matches))
        .collect();
    assert_eq!(
        sorted,
        [
            ("episode.mkv".to_owned(), false),
            ("Show.S01E02.srt".to_owned(), false),
        ]
    );
}

#[test]
fn reads_episodes_from_file_names() {
    let episode = |name: &str| file_episode(&file(name, 1));
    assert_eq!(episode("Show.S01E02.mkv"), Some((1, 2)));
    assert_eq!(episode("show s2.e10 1080p.mkv"), Some((2, 10)));
    assert_eq!(episode("Show.3x04.mkv"), Some((3, 4)));
    assert_eq!(episode("Show.1080p.mkv"), None);
    assert_eq!(episode("Shows01E02.mkv"), None);
    let declared = RsRequestFiles {
        season: Some(4),
        episode: Some(5),
        ..file("x.mkv", 1)
    };
    assert_eq!(file_episode(&declared), Some((4, 5)));
}

#[test]
fn a_season_lists_its_episodes_in_order_and_picks_none() {
    let files = vec![
        file("Show.S04E02.mkv", 10),
        file("Show.S03E09.mkv", 50),
        file("Show.S04E01.mkv", 5),
        file("Show.S04E03.srt", 1),
        file("sample.mkv", 1),
        file("Show.S04E01.sample.mkv", 2),
        file("Show.S04E04E05.mkv", 20),
    ];
    let season = SourceTarget::Season {
        serie: "s".into(),
        season: 4,
    };
    assert!(!season.plays());
    assert_eq!(best_file(&files, &season), None);
    let sorted: Vec<(String, bool, Option<u32>)> = (sort_files(&files, &season).into_iter())
        .map(|f| (f.name, f.matches, f.episode))
        .collect();
    assert_eq!(
        sorted,
        [
            ("Show.S04E01.mkv".to_owned(), true, Some(1)),
            ("Show.S04E02.mkv".to_owned(), true, Some(2)),
            // Another season's, a sample, a subtitle: not episodes of this one.
            ("Show.S03E09.mkv".to_owned(), false, None),
            // Two episodes in one file: not one of them.
            ("Show.S04E04E05.mkv".to_owned(), false, None),
            // Episode 1's sample: one file per episode, the largest.
            ("Show.S04E01.sample.mkv".to_owned(), false, None),
            ("sample.mkv".to_owned(), false, None),
            ("Show.S04E03.srt".to_owned(), false, None),
        ]
    );
}

#[test]
fn a_season_s_file_finds_its_episode() {
    use super::request_episode;

    let declared = RsRequest {
        season: Some(4),
        episode: Some(7),
        ..request("Show.Complete.mkv")
    };
    assert_eq!(request_episode(&declared, 4), Some(7));
    assert_eq!(request_episode(&declared, 5), None);
    assert_eq!(request_episode(&request("Show.S04E08.mkv"), 4), Some(8));
    assert_eq!(request_episode(&request("Show.S04.Pack.mkv"), 4), None);
    // The file chosen wins over what the pack declares.
    let chosen = RsRequest {
        selected_file: Some("Show.S04E02.mkv".into()),
        ..declared.clone()
    };
    assert_eq!(request_episode(&chosen, 4), Some(2));
    // A file chosen that names no episode: only what is declared, never the pack's name.
    let pack = RsRequest {
        filename: None,
        selected_file: Some("sample.mkv".into()),
        files: Some(vec![file("Show.S04E01.mkv", 9), file("sample.mkv", 1)]),
        ..request("x")
    };
    assert_eq!(request_episode(&pack, 4), None);
    // A pack, or a name of several episodes, is no one episode.
    let listed = RsRequest {
        selected_file: None,
        ..pack.clone()
    };
    assert_eq!(request_episode(&listed, 4), None);
    assert_eq!(
        request_episode(&request("Show.S04E01-E10.1080p.torrent"), 4),
        None
    );
    assert_eq!(request_episode(&request("Show.S04E01E02.mkv"), 4), None);
    let combined = RsRequest {
        selected_file: Some("Show.S04E01-E10.mkv".into()),
        ..request("pack")
    };
    assert_eq!(request_episode(&combined, 4), None);
    assert_eq!(
        request_episode(&request("Show.S04E01-720p.mkv"), 4),
        Some(1)
    );

    let season = SourceTarget::Season {
        serie: "show".into(),
        season: 4,
    };
    // Linked to its episode before (a waiting file): Prepare keeps it.
    let mut waiting = RsRequest {
        season: Some(4),
        episode: Some(2),
        selected_file: Some("Show.S03E02.mkv".into()),
        ..request("pack")
    };
    super::link_to(&mut waiting, &season);
    assert_eq!((waiting.season, waiting.episode), (Some(4), Some(2)));
    let linked = pack_for(
        &RsGroupDownload {
            group: true,
            requests: vec![request("Show.S04E01.mkv"), request("Show.S04.Extras.mkv")],
            ..Default::default()
        },
        &season,
    );
    let episodes: Vec<(Option<u32>, Option<u32>)> = (linked.requests.iter())
        .map(|r| (r.season, r.episode))
        .collect();
    assert_eq!(episodes, [(Some(4), Some(1)), (Some(4), None)]);
    assert!(
        (linked.requests.iter()).all(|r| r.albums.as_deref() == Some(&["show".to_owned()][..]))
    );
}

#[test]
fn links_a_pack_to_its_episode() {
    let pack = RsGroupDownload {
        group: true,
        requests: vec![request("a.mkv"), request("b.mkv")],
        ..Default::default()
    };
    let target = SourceTarget::Episode {
        serie: "show".into(),
        season: 1,
        number: 2,
    };
    let linked = pack_for(&pack, &target);
    let series = linked.infos.as_ref().unwrap().add_series.clone().unwrap();
    assert_eq!(series.len(), 1);
    assert_eq!((series[0].season, series[0].episode), (Some(1), Some(2)));
    assert!(linked.requests.iter().all(|r| r.season == Some(1)
        && r.episode == Some(2)
        && r.albums.as_deref() == Some(&["show".to_owned()][..])));
    // Linked once, however often.
    let again = pack_for(&linked, &target);
    assert_eq!(again.infos.unwrap().add_series.unwrap().len(), 1);
    let movie = pack_for(&pack, &SourceTarget::Movie("film".into()));
    assert_eq!(movie.infos.unwrap().movie.as_deref(), Some("film"));
}

#[tokio::test]
async fn picks_a_file_the_server_lists_only_once_processed() {
    use std::sync::Arc;

    use rs_plugin_common_interfaces::request::RsRequestStatus;

    use super::{Added, add_request};
    use crate::client::{ClientOptions, RedseatClient};
    use crate::cloud::ServerToken;
    use crate::library::LibraryApi;
    use crate::test_support::FakeTransport;
    use crate::transport::Body;
    use crate::types::media::Media;

    let fake = FakeTransport::new(|request| {
        let Some(Body::Json(body)) = &request.body else {
            panic!("a JSON body");
        };
        let mut sent: RsRequest = serde_json::from_value(body.clone()).unwrap();
        // Adding never asks for a permanent link: any other path panics.
        Ok(match request.path.as_str() {
            // Listed only once processed; the chosen file gives the final link.
            "/libraries/lib/plugins/requests/process" => {
                match sent.selected_file {
                    None => {
                        sent.status = RsRequestStatus::NeedFileSelection;
                        sent.files = Some(vec![file("sample.txt", 10), file("Film.mkv", 9000)]);
                    }
                    Some(_) => sent.status = RsRequestStatus::FinalPublic,
                }
                FakeTransport::json(serde_json::to_value(&sent).unwrap())
            }
            "/libraries/lib/movies/film/search" => {
                assert_eq!(sent.selected_file.as_deref(), Some("Film.mkv"));
                assert_eq!(sent.status, RsRequestStatus::FinalPublic);
                FakeTransport::json(
                    serde_json::to_value(Media {
                        id: "m1".into(),
                        ..Default::default()
                    })
                    .unwrap(),
                )
            }
            path => panic!("unexpected {path}"),
        })
    });
    let client = RedseatClient::new(ClientOptions::new(Arc::clone(&fake) as _));
    client.set_token(ServerToken {
        token: "t".into(),
        expires: i64::MAX,
    });
    let library = serde_json::from_value(serde_json::json!({
        "id": "lib", "name": "Films", "source": "PathProvider", "type": "movies"
    }))
    .unwrap();
    let api = LibraryApi::new(client, library);
    let request = RsRequest {
        status: RsRequestStatus::Unprocessed,
        ..request("Film.torrent")
    };
    let action = add_request(
        &api,
        request,
        &SourceTarget::Movie("film".into()),
        super::Several::Ask,
    )
    .await
    .unwrap();
    assert_eq!(action, Added::Done(SourceAction::Added));
    let processed = (fake.requests().iter())
        .filter(|r| r.path.ends_with("/process"))
        .count();
    assert_eq!(processed, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_listener_hears_on_the_runtime_whoever_calls() {
    use std::sync::{Arc, Mutex};

    use super::Sources;
    use crate::app::ServerCopy;
    use crate::mirror::MirrorOptions;
    use crate::mirror::tests::{TempDir, until};

    let dir = TempDir::new();
    let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
        .await
        .unwrap();
    let (heard, outside) = (Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
    // Made and searched again from a thread of the app's, outside tokio.
    let sources = {
        let (heard, outside) = (Arc::clone(&heard), Arc::clone(&outside));
        std::thread::spawn(move || {
            let sources = Sources::new(
                copy,
                "photos",
                SourceTarget::Movie("film".into()),
                move || {
                    *heard.lock().unwrap() += 1;
                    if tokio::runtime::Handle::try_current().is_err() {
                        *outside.lock().unwrap() += 1;
                    }
                },
            );
            sources.search_again();
            sources
        })
        .join()
        .unwrap()
    };
    until("heard", async || *heard.lock().unwrap() >= 2).await;
    assert_eq!(*outside.lock().unwrap(), 0, "always on the runtime");
    drop(sources);
}

#[tokio::test]
async fn a_source_a_service_must_fetch_waits_for_the_choice_then_prepare_names_its_title() {
    use std::sync::Arc;

    use rs_plugin_common_interfaces::domain::request_processing::RsRequestProcessing;
    use rs_plugin_common_interfaces::request::RsRequestStatus;

    use super::{Added, add_request, prepare};
    use crate::client::{ClientOptions, RedseatClient};
    use crate::cloud::ServerToken;
    use crate::library::LibraryApi;
    use crate::test_support::FakeTransport;
    use crate::transport::Body;

    let fake = FakeTransport::new(|request| {
        let Some(Body::Json(body)) = &request.body else {
            panic!("a JSON body");
        };
        Ok(match request.path.as_str() {
            // A torrent a plugin must fetch first.
            "/libraries/lib/plugins/requests/process" => {
                let mut sent: RsRequest = serde_json::from_value(body.clone()).unwrap();
                sent.status = RsRequestStatus::RequireAdd;
                sent.plugin_name = Some("TorBox".into());
                FakeTransport::json(serde_json::to_value(&sent).unwrap())
            }
            "/libraries/lib/plugins/requests/add" => {
                FakeTransport::json(serde_json::to_value(RsRequestProcessing::default()).unwrap())
            }
            path => panic!("unexpected {path}"),
        })
    });
    let client = RedseatClient::new(ClientOptions::new(Arc::clone(&fake) as _));
    client.set_token(ServerToken {
        token: "t".into(),
        expires: i64::MAX,
    });
    let library = serde_json::from_value(serde_json::json!({
        "id": "lib", "name": "Shows", "source": "PathProvider", "type": "shows"
    }))
    .unwrap();
    let api = LibraryApi::new(client, library);
    let sent_to_prepare = || -> RsRequest {
        let requests = fake.requests();
        let add = (requests.iter().rev())
            .find(|r| r.path.ends_with("/requests/add"))
            .unwrap();
        let Some(Body::Json(body)) = &add.body else {
            panic!("a JSON body");
        };
        serde_json::from_value(body["request"].clone()).unwrap()
    };

    let added = |name: &'static str, target: SourceTarget| {
        let api = api.clone();
        async move {
            match add_request(&api, request(name), &target, super::Several::Ask)
                .await
                .unwrap()
            {
                Added::Wait(waiting) => *waiting,
                other => panic!("{other:?}"),
            }
        }
    };
    let movie = SourceTarget::Movie("film".into());
    let waiting = added("Film.torrent", movie.clone()).await;
    assert_eq!(waiting.status, RsRequestStatus::RequireAdd);
    // Nothing is added until the user chooses.
    assert!(fake.requests().iter().all(|r| !r.path.ends_with("/add")));
    prepare(&api, waiting, &movie).await.unwrap();
    assert_eq!(sent_to_prepare().movie.as_deref(), Some("film"));

    let episode = SourceTarget::Episode {
        serie: "show".into(),
        season: 1,
        number: 2,
    };
    let waiting = added("Show.S01E02.torrent", episode.clone()).await;
    prepare(&api, waiting, &episode).await.unwrap();
    let sent = sent_to_prepare();
    assert_eq!(sent.albums, Some(vec!["show".to_owned()]));
    assert_eq!((sent.season, sent.episode), (Some(1), Some(2)));
}

// --- Play Best and Add Best, against the mirror's fake server

mod best {
    use std::sync::Arc;
    use std::time::Duration;

    use rs_plugin_common_interfaces::domain::request_processing::RsRequestProcessing;
    use rs_plugin_common_interfaces::request::{RsGroupDownload, RsRequest, RsRequestStatus};
    use serde_json::Value;

    use super::{event, file, request};
    use crate::app::ServerCopy;
    use crate::app::sources::SourceTarget;
    use crate::app::sources::{
        AudioTier, BestAction, BestRun, QualityOrder, SourceAction, SourcePlay, Sources, VideoTier,
    };
    use crate::app::uploads::UploadStatus;
    use crate::mirror::MirrorOptions;
    use crate::mirror::tests::{FakeServer, TempDir, sample_library, server_api, until};
    use crate::transport::{Body, Request, Response};
    use crate::types::media::Media;
    use crate::{Error, Result};

    struct Setup {
        _dir: TempDir,
        fake: Arc<FakeServer>,
        copy: ServerCopy,
    }

    impl Setup {
        /// A copy connected to a server whose plugins answer with `routes`.
        async fn new(
            routes: impl Fn(&Request, RsRequest) -> Option<Result<Value>> + Send + Sync + 'static,
        ) -> Setup {
            let dir = TempDir::new();
            let fake = FakeServer::new(vec![sample_library("photos")]);
            *fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &Request| {
                let Some(Body::Json(body)) = &request.body else {
                    return None;
                };
                // `/requests/add` wraps the request.
                let sent = body.get("request").unwrap_or(body);
                // Not a request (a download's group): an empty one.
                let sent = serde_json::from_value(sent.clone()).unwrap_or_default();
                let answer = routes(request, sent)?;
                Some(answer.map(|value| Response {
                    status: 200,
                    headers: Vec::new(),
                    body: value.to_string().into_bytes(),
                }))
            }));
            let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
                .await
                .unwrap();
            let server = Arc::clone(&fake);
            copy.connect(async move { Ok::<_, Error>(server_api(server)) });
            until("connected", async || {
                copy.mirror().library_api("photos").is_some()
            })
            .await;
            Setup {
                _dir: dir,
                fake,
                copy,
            }
        }

        /// The search finds `requests`, one result each.
        fn finds(&self, requests: Vec<RsRequest>) {
            self.finds_events(vec![event("indexer", requests, None)]);
        }

        fn finds_events(
            &self,
            events: Vec<rs_plugin_common_interfaces::lookup::SseLookupSearchEvent>,
        ) {
            *self.fake.search_events.lock().unwrap() = (events.iter())
                .map(|event| serde_json::to_value(event).unwrap())
                .collect();
        }

        fn sources(&self, target: SourceTarget) -> Sources {
            Sources::new(self.copy.clone(), "photos", target, || {})
        }

        /// The names of the requests sent to `path_end`, in order.
        fn sent(&self, path_end: &str) -> Vec<String> {
            (self.fake.requests().iter())
                .filter(|r| r.path.ends_with(path_end))
                .map(|r| {
                    let Some(Body::Json(body)) = &r.body else {
                        panic!("a JSON body");
                    };
                    let sent = body.get("request").unwrap_or(body);
                    sent["filename"].as_str().unwrap_or_default().to_owned()
                })
                .collect()
        }
    }

    async fn searched(sources: &Sources) {
        until("searched", async || !sources.view().searching).await;
    }

    #[tokio::test]
    async fn a_play_stopped_before_its_answer_is_not_left_opening() {
        let setup = Setup::new(|_, _| None).await;
        // Two sources find the same: both groups show it.
        setup.finds_events(vec![
            event("indexer", vec![request("Film.1080p.mkv")], None),
            event("another", vec![request("Film.1080p.mkv")], None),
        ]);
        let sources = setup.sources(film());
        searched(&sources).await;
        let key = sources.view().groups[0].results[0].key.clone();
        assert_eq!(
            sources.view().groups[1].results[0].key,
            key,
            "the same result"
        );
        let actions = |sources: &Sources| {
            (sources.view().groups.iter())
                .flat_map(|group| group.results.iter().map(|result| result.action.clone()))
                .collect::<Vec<_>>()
        };
        let action = |sources: &Sources| {
            let actions = actions(sources);
            assert!(actions.iter().all(|a| *a == actions[0]), "{actions:?}");
            actions[0].clone()
        };

        let opening = SourceAction::Working("Opening…".into());
        sources.set_action(&key, opening.clone());
        drop(super::super::Opening(
            &sources.shared,
            &key,
            opening.clone(),
        ));
        assert_eq!(
            action(&sources),
            SourceAction::Idle,
            "stopped while opening"
        );

        // Answered before it stopped: its answer stays.
        let _opening = super::super::Opening(&sources.shared, &key, opening);
        sources.set_action(&key, SourceAction::AddToWatch);
        drop(_opening);
        assert_eq!(action(&sources), SourceAction::AddToWatch);
    }

    async fn ended(sources: &Sources) -> BestRun {
        until("the run ended", async || {
            let best = sources.view().best_run;
            !best.is_running() && best != BestRun::Idle
        })
        .await;
        sources.view().best_run
    }

    fn film() -> SourceTarget {
        SourceTarget::Movie("film".into())
    }

    fn failed(request: &Request) -> Option<Result<Value>> {
        Some(Err(Error::from_status(
            500,
            Some(&request.path),
            b"dead link",
        )))
    }

    /// Processed: a public link to its chosen file, else to itself.
    fn streams(mut sent: RsRequest) -> Option<Result<Value>> {
        let file = sent.selected_file.clone().or(sent.filename.clone());
        sent.status = RsRequestStatus::FinalPublic;
        sent.url = format!("https://cdn.test/{}", file.unwrap_or_default());
        Some(Ok(serde_json::to_value(sent).unwrap()))
    }

    fn pack(names: &[&str]) -> RsGroupDownload {
        RsGroupDownload {
            group: true,
            group_filename: Some("Pack".into()),
            requests: names.iter().map(|name| request(name)).collect(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn play_best_passes_a_failing_source_and_a_pack_over() {
        let setup = Setup::new(|request, sent| {
            if !request.path.ends_with("/plugins/requests/process") {
                return None;
            }
            match sent.filename.as_deref() {
                Some("A.2160p.DV.mkv") => failed(request),
                _ => streams(sent),
            }
        })
        .await;
        let mut found = event(
            "indexer",
            vec![
                request("C.720p.mkv"),
                request("A.2160p.DV.mkv"),
                request("B.1080p.mkv"),
            ],
            None,
        );
        found
            .downloads
            .push(pack(&["P.2160p.DV.Atmos.mkv", "Q.mkv"]));
        setup.finds_events(vec![found]);
        let sources = setup.sources(film());
        searched(&sources).await;

        let url = sources.play_best().await;
        assert_eq!(url.as_deref(), Some("https://cdn.test/B.1080p.mkv"));
        assert_eq!(setup.sent("/process"), ["A.2160p.DV.mkv", "B.1080p.mkv"]);
        let view = sources.view();
        assert_eq!(view.best_run, BestRun::Idle);
        // The results' own actions stay.
        assert!(
            (view.groups.iter().flat_map(|g| &g.results)).all(|r| r.action == SourceAction::Idle)
        );
    }

    #[tokio::test]
    async fn play_best_plays_the_episodes_file() {
        let setup = Setup::new(|request, sent| {
            request
                .path
                .ends_with("/plugins/requests/process")
                .then(|| streams(sent))?
        })
        .await;
        let in_files = |name: &str, files: &[&str]| RsRequest {
            files: Some(files.iter().map(|f| file(f, 10)).collect()),
            ..request(name)
        };
        setup.finds(vec![
            // Its files hold other episodes only: passed over.
            in_files(
                "Show.S01.2160p.mkv",
                &["Show.S01E01.mkv", "Show.S01E03.mkv"],
            ),
            in_files(
                "Show.S01.1080p.mkv",
                &["Show.S01E01.mkv", "Show.S01E02.mkv"],
            ),
        ]);
        let episode = SourceTarget::Episode {
            serie: "show".into(),
            season: 1,
            number: 2,
        };
        let sources = setup.sources(episode);
        searched(&sources).await;
        let stream = sources.play_best_stream().await.unwrap();
        assert_eq!(stream.url, "https://cdn.test/Show.S01E02.mkv");
        assert_eq!(stream.name, "Show.S01E02.mkv", "the file chosen");
        assert_eq!(setup.sent("/process"), ["Show.S01.1080p.mkv"]);
    }

    #[tokio::test]
    async fn play_best_says_why_nothing_plays() {
        let setup = Setup::new(|request, _| {
            request
                .path
                .ends_with("/plugins/requests/process")
                .then(|| failed(request))?
        })
        .await;
        setup.finds(vec![
            request("A.1080p.mkv"),
            // Only the server can read it.
            RsRequest {
                status: RsRequestStatus::RequireAdd,
                ..request("B.720p.mkv")
            },
        ]);
        let sources = setup.sources(film());
        assert_eq!(sources.play_best().await, None);
        let nothing = |message: &str| BestRun::Nothing {
            action: BestAction::Play,
            message: message.to_owned(),
        };
        assert_eq!(
            sources.view().best_run,
            nothing("None of the 2 sources could be streamed. Add one to your library instead.")
        );
        assert_eq!(setup.sent("/process"), ["A.1080p.mkv"]);

        // Packs only.
        let mut packs = event("indexer", vec![], None);
        packs.downloads.push(pack(&["P.mkv", "Q.mkv"]));
        setup.finds_events(vec![packs]);
        sources.search_again();
        assert_eq!(sources.view().best_run, BestRun::Idle);
        assert_eq!(sources.play_best().await, None);
        assert_eq!(
            sources.view().best_run,
            nothing("None of the 1 sources can be tried.")
        );

        setup.finds(vec![]);
        sources.search_again();
        assert_eq!(sources.play_best().await, None);
        assert_eq!(sources.view().best_run, nothing("No sources found."));
    }

    /// The URLs a player could not open stay off the player: a magnet link processing
    /// gives (`A.`), a source only the server reads (`B.`, `{"stream": true}`). Both
    /// are added instead, the server downloading them.
    #[tokio::test]
    async fn a_magnet_link_or_a_source_only_the_server_reads_is_added_not_played() {
        let setup = Setup::new(|request, mut sent| {
            let path = request.path.as_str();
            if path.ends_with("/plugins/requests/process") {
                return match sent.filename.as_deref() {
                    Some(name) if name.starts_with("A.") => {
                        sent.status = RsRequestStatus::FinalPublic;
                        sent.url = "magnet:?xt=urn:btih:abc".into();
                        Some(Ok(serde_json::to_value(sent).unwrap()))
                    }
                    Some(name) if name.starts_with("B.") => {
                        Some(Ok(serde_json::json!({ "stream": true })))
                    }
                    _ => streams(sent),
                };
            }
            if path == "/libraries/photos/movies/film/search" {
                return Some(Ok(downloading("added")));
            }
            None
        })
        .await;
        setup.finds(vec![
            request("A.2160p.mkv"),
            request("B.1080p.mkv"),
            request("C.720p.mkv"),
        ]);
        let sources = setup.sources(film());
        searched(&sources).await;
        let key = |name: &str| {
            let view = sources.view();
            let found = (view.groups.iter().flat_map(|g| &g.results)).find(|r| r.name == name);
            found.unwrap().key.clone()
        };
        let action = |key: &str| sources.view().result(key).unwrap().action.clone();

        // Play: not handed to a player, added to watch.
        for name in ["A.2160p.mkv", "B.1080p.mkv"] {
            let key = key(name);
            assert_eq!(sources.play(&key, None).await.unwrap(), SourcePlay::NotYet);
            assert_eq!(action(&key), SourceAction::AddToWatch, "{name}");
        }

        // Play Best passes both over, as a source that must be added.
        let url = sources.play_best().await;
        assert_eq!(url.as_deref(), Some("https://cdn.test/C.720p.mkv"));
        assert_eq!(
            setup.sent("/process"),
            [
                "A.2160p.mkv",
                "B.1080p.mkv",
                "A.2160p.mkv",
                "B.1080p.mkv",
                "C.720p.mkv"
            ]
        );

        // Added: the server downloads the magnet link, and reads the other itself.
        for name in ["A.2160p.mkv", "B.1080p.mkv"] {
            let key = key(name);
            sources.add(&key, None);
            until("added", async || action(&key) == SourceAction::Added).await;
        }
        let saved: Vec<String> = (setup.fake.requests().iter())
            .filter(|r| r.path == "/libraries/photos/movies/film/search")
            .map(|r| match &r.body {
                Some(Body::Json(body)) => body["url"].as_str().unwrap_or_default().to_owned(),
                _ => panic!("a JSON body"),
            })
            .collect();
        assert_eq!(
            saved,
            ["magnet:?xt=urn:btih:abc", "https://source.test/B.1080p.mkv"]
        );
    }

    #[tokio::test]
    async fn play_best_follows_the_viewers_quality_order() {
        let setup = Setup::new(|request, _| {
            request
                .path
                .ends_with("/plugins/requests/process")
                .then(|| failed(request))?
        })
        .await;
        setup.finds(vec![
            request("A.2160p.DV.mkv"),
            request("B.1080p.mkv"),
            request("C.720p.mkv"),
        ]);
        let sources = setup.sources(film());
        // 720p first, 4K Dolby Vision off.
        sources.set_quality(super::order(
            &[(VideoTier::Hd720p, true), (VideoTier::DolbyVision4k, false)],
            &[],
        ));
        searched(&sources).await;
        let view = sources.view();
        assert_eq!(
            view.result(view.best.as_deref().unwrap()).unwrap().name,
            "C.720p.mkv"
        );
        assert_eq!(sources.play_best().await, None);
        assert_eq!(setup.sent("/process"), ["C.720p.mkv", "B.1080p.mkv"]);
        assert_eq!(
            sources.view().best_run,
            BestRun::Nothing {
                action: BestAction::Play,
                message:
                    "None of the 2 sources could be streamed. Add one to your library instead."
                        .into(),
            }
        );

        // Changed while the screen is open: the best follows at once, and the order
        // stays for the next search.
        sources.set_quality(QualityOrder::default());
        let view = sources.view();
        assert_eq!(
            view.result(view.best.as_deref().unwrap()).unwrap().name,
            "A.2160p.DV.mkv"
        );
        sources.set_quality(super::order(&[(VideoTier::Fhd1080p, true)], &[]));
        sources.search_again();
        searched(&sources).await;
        let view = sources.view();
        assert_eq!(
            view.result(view.best.as_deref().unwrap()).unwrap().name,
            "B.1080p.mkv"
        );
    }

    #[tokio::test]
    async fn add_best_skips_a_class_turned_off_and_says_when_every_result_is() {
        let setup = Setup::new(|request, mut sent| {
            let path = request.path.as_str();
            if path.ends_with("/plugins/requests/process") {
                sent.status = RsRequestStatus::FinalPublic;
                return Some(Ok(serde_json::to_value(sent).unwrap()));
            }
            if path == "/libraries/photos/movies/film/search" {
                return Some(Ok(serde_json::to_value(Media::default()).unwrap()));
            }
            None
        })
        .await;
        let mut found = event(
            "indexer",
            vec![request("A.2160p.mkv"), request("B.1080p.Atmos.mkv")],
            None,
        );
        found.downloads.push(pack(&["P.720p.mkv", "Q.720p.mkv"]));
        setup.finds_events(vec![found]);
        let sources = setup.sources(film());
        sources.set_quality(super::order(&[(VideoTier::Uhd4k, false)], &[]));
        sources.add_best();
        let BestRun::Added { key, .. } = ended(&sources).await else {
            panic!("not added: {:?}", sources.view().best_run);
        };
        assert_eq!(
            sources.view().result(&key).unwrap().name,
            "B.1080p.Atmos.mkv"
        );
        assert_eq!(setup.sent("/process"), ["B.1080p.Atmos.mkv"]);

        // Every result in a class turned off (the pack aside): the TV's words, the
        // pack counted as the TV counts it.
        sources.set_quality(super::order(
            &[(VideoTier::Uhd4k, false)],
            &[(AudioTier::Atmos, false)],
        ));
        sources.add_best();
        let message = "None of the 3 sources match your quality settings.";
        assert_eq!(
            ended(&sources).await,
            BestRun::Nothing {
                action: BestAction::Add,
                message: message.into(),
            }
        );
        assert_eq!(sources.view().best_message.as_deref(), Some(message));
        assert_eq!(sources.view().best, None);
        assert_eq!(sources.play_best().await, None);
        assert_eq!(
            sources.view().best_run,
            BestRun::Nothing {
                action: BestAction::Play,
                message: message.into(),
            }
        );
        assert_eq!(
            setup.sent("/process"),
            ["B.1080p.Atmos.mkv"],
            "nothing tried"
        );
    }

    #[tokio::test]
    async fn add_best_adds_the_first_that_works() {
        let setup = Setup::new(|request, mut sent| {
            let path = request.path.as_str();
            if path.ends_with("/plugins/requests/process") {
                return match sent.filename.as_deref() {
                    Some(name) if name.starts_with("A.") => failed(request),
                    // A torrent a plugin must fetch first.
                    Some(name) if name.starts_with("C.") => {
                        sent.status = RsRequestStatus::RequireAdd;
                        Some(Ok(serde_json::to_value(sent).unwrap()))
                    }
                    _ => {
                        sent.status = RsRequestStatus::FinalPublic;
                        Some(Ok(serde_json::to_value(sent).unwrap()))
                    }
                };
            }
            if path.ends_with("/plugins/requests/add") {
                return Some(Ok(
                    serde_json::to_value(RsRequestProcessing::default()).unwrap()
                ));
            }
            if path == "/libraries/photos/movies/film/search" {
                return Some(Ok(downloading("added")));
            }
            None
        })
        .await;
        setup.finds(vec![request("A.2160p.mkv"), request("B.1080p.mkv")]);
        let sources = setup.sources(film());
        sources.add_best();
        let BestRun::Added {
            key,
            queued,
            message,
        } = ended(&sources).await
        else {
            panic!("not added: {:?}", sources.view().best_run);
        };
        assert!(!queued);
        assert_eq!(message, "Adding 1080p to your library.");
        assert_eq!(
            sources.view().best_message.as_deref(),
            Some(message.as_str())
        );
        let added = sources.view().result(&key).cloned().unwrap();
        assert_eq!(added.name, "B.1080p.mkv");
        assert_eq!(added.media, None, "Play Now once downloaded");
        assert_eq!(setup.sent("/process"), ["A.2160p.mkv", "B.1080p.mkv"]);
        assert_eq!(setup.sent("/film/search"), ["B.1080p.mkv"]);

        // Prepared by the server first; no quality: its name.
        setup.finds(vec![request("C.mkv")]);
        sources.search_again();
        sources.add_best();
        assert_eq!(
            ended(&sources).await,
            BestRun::Added {
                key: sources.view().ranked()[0].key.clone(),
                queued: true,
                message:
                    "The server is preparing C.mkv. It appears in your library when it is ready."
                        .into(),
            }
        );
        assert_eq!(setup.sent("/requests/add"), ["C.mkv"]);

        setup.finds(vec![request("A.2160p.mkv")]);
        sources.search_again();
        sources.add_best();
        let BestRun::Nothing { action, message } = ended(&sources).await else {
            panic!("added");
        };
        assert_eq!(action, BestAction::Add);
        assert!(
            message.starts_with("None of the 1 sources could be added. Last error: "),
            "{message}"
        );
    }

    /// A source a service must fetch first is neither played nor added without the
    /// user: the choice shows, Prepare runs the add flow and its progress follows.
    #[tokio::test(flavor = "multi_thread")]
    async fn verify_stores_the_check_s_session_then_the_result_plays_again() {
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::app::blockers::{NO_SESSIONS, SiteCheck};
        use crate::app::readiness::ChoiceAction;
        use crate::app::sites::BrowserCookie;
        use rs_plugin_common_interfaces::request::{RsRequireUser, RsUserAction};

        let keeps_sessions = Arc::new(AtomicBool::new(false));
        let keeps = Arc::clone(&keeps_sessions);
        let setup = Setup::new(move |request, mut sent| {
            let path = request.path.as_str();
            if path.ends_with("/plugins/requests/process") {
                sent.status = RsRequestStatus::RequireUser;
                sent.require_user = Some(RsRequireUser {
                    action: RsUserAction::Verify,
                    url: "https://www.a.example/check".into(),
                });
                return Some(Ok(serde_json::to_value(sent).unwrap()));
            }
            if path == "/sessions" {
                // An older server has no sessions: 404.
                if !keeps.load(Ordering::SeqCst) {
                    return Some(Err(Error::from_status(404, Some("/sessions"), b"{}")));
                }
                let Some(Body::Json(body)) = &request.body else {
                    return None;
                };
                return Some(Ok(body.clone()));
            }
            None
        })
        .await;
        setup.finds(vec![request("A.2160p.mkv")]);
        let sources = setup.sources(film());
        searched(&sources).await;
        let key = sources.view().ranked()[0].key.clone();
        assert_eq!(sources.play(&key, None).await.unwrap(), SourcePlay::NotYet);
        let SourceAction::Choice(choice) = sources.view().result(&key).unwrap().action.clone()
        else {
            panic!("a choice");
        };
        let ChoiceAction::Verify { url, .. } = &choice.options[0].action else {
            panic!("verify: {choice:?}");
        };
        let cookie = BrowserCookie {
            name: "check".into(),
            value: "v".into(),
            domain: ".a.example".into(),
            path: "/".into(),
            secure: true,
            expires: None,
        };
        let session = (SiteCheck::of_url(url).unwrap())
            .session(&[cookie], "Mozilla/5.0 Test")
            .unwrap();

        // Not kept: the result still waits, the text says why.
        assert_eq!(
            sources.store_session(&key, &session).await,
            Err(format!("Couldn’t save the check: {NO_SESSIONS}"))
        );
        assert!(matches!(
            sources.view().result(&key).unwrap().action,
            SourceAction::Choice(_)
        ));
        // Kept: back to Play, which the app does again.
        keeps_sessions.store(true, Ordering::SeqCst);
        assert_eq!(sources.store_session(&key, &session).await, Ok(()));
        assert_eq!(
            sources.view().result(&key).unwrap().action,
            SourceAction::Idle
        );
        assert!(film().plays());
    }

    #[tokio::test]
    async fn a_source_a_service_must_fetch_shows_the_choice_and_prepare_follows_it() {
        use crate::app::readiness::ChoiceAction;
        use crate::types::ElementAction;
        use crate::types::request_processing::{
            RequestProcessingMessage, RequestProcessingWithAction,
        };
        use rs_plugin_common_interfaces::request::RsProcessingStatus;

        let setup = Setup::new(|request, mut sent| {
            let path = request.path.as_str();
            if path.ends_with("/plugins/requests/process") {
                sent.status = RsRequestStatus::RequireAdd;
                sent.plugin_name = Some("TorBox".into());
                return Some(Ok(serde_json::to_value(sent).unwrap()));
            }
            if path.ends_with("/plugins/requests/add") {
                let id = if sent.url.contains("B.1080p") {
                    "rp2"
                } else {
                    "rp1"
                };
                let processing = RsRequestProcessing {
                    id: id.into(),
                    ..Default::default()
                };
                return Some(Ok(serde_json::to_value(processing).unwrap()));
            }
            None
        })
        .await;
        until("events", async || setup.fake.has_event_stream()).await;
        setup.finds(vec![request("A.2160p.mkv"), request("B.1080p.mkv")]);
        let sources = setup.sources(film());
        searched(&sources).await;
        let ranked = sources
            .view()
            .ranked()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let (a, b) = (ranked[0].key.clone(), ranked[1].key.clone());
        let result = |key: &str| sources.view().result(key).cloned().unwrap();
        let actions = |key: &str| match result(key).action {
            SourceAction::Choice(choice) => (choice.options.into_iter())
                .map(|o| o.action)
                .collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };

        // Play and Add both stop at the choice.
        assert_eq!(sources.play(&a, None).await.unwrap(), SourcePlay::NotYet);
        assert_eq!(
            actions(&a),
            [
                ChoiceAction::Prepare,
                ChoiceAction::PlayAnother,
                ChoiceAction::Cancel
            ]
        );
        sources.add(&b, None);
        until("choice", async || {
            matches!(result(&b).action, SourceAction::Choice(_))
        })
        .await;
        assert!(setup.sent("/requests/add").is_empty(), "added unasked");
        // Cancel: back to Play and Add, nothing to prepare.
        sources.reset(&b);
        assert_eq!(result(&b).action, SourceAction::Idle);
        sources.prepare(&b);
        assert_eq!(result(&b).action, SourceAction::Idle);

        // Prepare: the add flow, joined to the title, then its progress.
        sources.prepare(&a);
        until("preparing", async || {
            result(&a).action == SourceAction::Preparing
        })
        .await;
        assert_eq!(setup.sent("/requests/add"), ["A.2160p.mkv"]);
        assert_eq!(
            result(&a).preparing.map(|p| p.status).as_deref(),
            Some("Waiting to start…")
        );
        let tell_of = |id: &str, action: ElementAction, progress: u32| {
            let message = RequestProcessingMessage {
                library: "photos".into(),
                processings: vec![RequestProcessingWithAction {
                    action,
                    processing: RsRequestProcessing {
                        id: id.into(),
                        progress,
                        status: RsProcessingStatus::Processing,
                        ..Default::default()
                    },
                }],
            };
            let payload = serde_json::to_value(message).unwrap();
            (setup.fake).send_event("request_processing", "requestProcessing", payload);
        };
        let tell = |action: ElementAction, progress: u32| tell_of("rp1", action, progress);
        tell(ElementAction::Updated, 42);
        until("progress", async || {
            result(&a)
                .preparing
                .is_some_and(|p| p.status == "Preparing… 42%")
        })
        .await;
        tell(ElementAction::Deleted, 100);
        until("done", async || result(&a).preparing.is_none()).await;
        assert_eq!(result(&a).action, SourceAction::Preparing);

        // A fast preparation that ends before the server's answer arrives: its end
        // is kept, not the answer's start.
        assert_eq!(sources.play(&b, None).await.unwrap(), SourcePlay::NotYet);
        *setup.fake.gated.lock().unwrap() = Some("photos".into());
        let gate = setup.fake.gate.lock().await;
        sources.prepare(&b);
        until("asked", async || {
            matches!(result(&b).action, SourceAction::Working(_))
        })
        .await;
        tell_of("rp2", ElementAction::Deleted, 100);
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(gate);
        until("prepared", async || {
            result(&b).action == SourceAction::Preparing
        })
        .await;
        assert_eq!(result(&b).preparing, None, "ended before the answer");

        // Its download failing before the server's answer arrives: the failure is
        // kept, not the answer's start.
        assert_eq!(sources.play(&a, None).await.unwrap(), SourcePlay::NotYet);
        let gate = setup.fake.gate.lock().await;
        sources.prepare(&a);
        let waiting = || {
            let waited = setup.fake.waited.lock().unwrap();
            let add = (waited.iter().rev()).find(|r| r.path.ends_with("/requests/add"));
            add.and_then(|sent| match &sent.body {
                Some(Body::Json(body)) => body["request"]["uploadId"].as_str().map(str::to_owned),
                _ => None,
            })
        };
        setup.fake.waited.lock().unwrap().clear();
        until("asked again", async || waiting().is_some()).await;
        let failed = serde_json::json!({"library": "photos", "progress": {
            "id": waiting().unwrap(), "type": {"failed": "the host is down"}
        }});
        (setup.fake).send_event("upload_progress", "uploadProgress", failed);
        until("failed", async || {
            matches!(result(&a).action, SourceAction::Failed(_))
        })
        .await;
        drop(gate);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            result(&a).action,
            SourceAction::Failed("the host is down".into())
        );
        assert_eq!(result(&a).preparing, None);
    }

    #[tokio::test]
    async fn chooses_once_every_source_answered() {
        let setup = Setup::new(|request, sent| {
            request
                .path
                .ends_with("/plugins/requests/process")
                .then(|| streams(sent))?
        })
        .await;
        setup
            .fake
            .hold_searches
            .store(true, std::sync::atomic::Ordering::SeqCst);
        setup.finds(vec![request("C.720p.mkv")]);
        let sources = Arc::new(setup.sources(film()));
        until("first answer", async || !sources.view().groups.is_empty()).await;
        let playing = tokio::spawn({
            let sources = Arc::clone(&sources);
            async move { sources.play_best().await }
        });
        until("waiting", async || {
            sources.view().best_run == BestRun::Searching(BestAction::Play)
        })
        .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(setup.sent("/process").is_empty(), "chose before the end");
        // A better one comes last.
        let better = event("other", vec![request("B.2160p.mkv")], None);
        setup
            .fake
            .send_search(serde_json::to_value(better).unwrap());
        setup.fake.end_searches();
        let url = playing.await.unwrap();
        assert_eq!(url.as_deref(), Some("https://cdn.test/B.2160p.mkv"));
    }

    #[tokio::test]
    async fn cancel_stops_a_run() {
        let setup = Setup::new(|request, mut sent| {
            if request.path.ends_with("/plugins/requests/process") {
                sent.status = RsRequestStatus::FinalPublic;
                return Some(Ok(serde_json::to_value(sent).unwrap()));
            }
            None
        })
        .await;
        setup.finds(vec![request("A.2160p.mkv"), request("B.1080p.mkv")]);
        let sources = setup.sources(film());
        searched(&sources).await;

        // Stopped while it checks the first.
        *setup.fake.gated.lock().unwrap() = Some("photos".into());
        let gate = setup.fake.gate.lock().await;
        sources.add_best();
        until("trying", async || {
            matches!(sources.view().best_run, BestRun::Trying { index: 0, .. })
        })
        .await;
        sources.cancel_best();
        assert_eq!(sources.view().best_run, BestRun::Idle);
        drop(gate);
        until("checked", async || !setup.sent("/process").is_empty()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(sources.view().best_run, BestRun::Idle);
        assert_eq!(setup.sent("/process"), ["A.2160p.mkv"], "tried another");
        assert!(setup.sent("/film/search").is_empty(), "added after cancel");

        // Stopped while it waits for the search.
        *setup.fake.gated.lock().unwrap() = None;
        setup
            .fake
            .hold_searches
            .store(true, std::sync::atomic::Ordering::SeqCst);
        sources.search_again();
        sources.add_best();
        assert_eq!(sources.view().best_run, BestRun::Searching(BestAction::Add));
        sources.cancel_best();
        until("first answer", async || !sources.view().groups.is_empty()).await;
        setup.fake.end_searches();
        searched(&sources).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(sources.view().best_run, BestRun::Idle);
        assert_eq!(setup.sent("/process").len(), 1);

        // A new search stops a run too.
        let sources = Arc::new(sources);
        sources.search_again();
        let playing = tokio::spawn({
            let sources = Arc::clone(&sources);
            async move { sources.play_best().await }
        });
        until("waiting", async || sources.view().best_run.is_running()).await;
        sources.search_again();
        assert_eq!(playing.await.unwrap(), None);
        assert_eq!(sources.view().best_run, BestRun::Idle);

        // The app drops Play Best's future: the run stops showing.
        let playing = tokio::spawn({
            let sources = Arc::clone(&sources);
            async move { sources.play_best().await }
        });
        until("waiting", async || sources.view().best_run.is_running()).await;
        playing.abort();
        until("idle", async || sources.view().best_run == BestRun::Idle).await;
    }

    #[tokio::test]
    async fn a_book_s_file_is_added_to_the_book_not_played() {
        let setup = Setup::new(|request, mut sent| {
            let path = request.path.as_str();
            if path.ends_with("/plugins/requests/process") {
                sent.status = RsRequestStatus::FinalPublic;
                return Some(Ok(serde_json::to_value(sent).unwrap()));
            }
            if path == "/libraries/photos/medias/download" {
                return Some(Ok(downloading("added")));
            }
            None
        })
        .await;
        setup.finds(vec![RsRequest {
            files: Some(vec![
                file("cover.jpg", 900),
                file("Book.epub", 100),
                file("Book.cbz", 500),
            ]),
            ..request("Book pack")
        }]);
        let target = SourceTarget::Book("book".into());
        assert!(!target.plays());
        let sources = setup.sources(target);
        searched(&sources).await;
        let key = sources.view().ranked()[0].key.clone();
        let action = || sources.view().result(&key).unwrap().action.clone();

        // Play asks to add it, without asking the server.
        assert_eq!(sources.play(&key, None).await.unwrap(), SourcePlay::NotYet);
        assert_eq!(action(), SourceAction::AddToWatch);
        assert!(setup.sent("/process").is_empty());

        // Added: its largest book file, joined to the book.
        sources.add(&key, None);
        until("added", async || action() == SourceAction::Added).await;
        let downloads: Vec<Value> = (setup.fake.requests().iter())
            .filter(|r| r.path.ends_with("/medias/download"))
            .map(|r| match &r.body {
                Some(Body::Json(body)) => body.clone(),
                _ => panic!("a JSON body"),
            })
            .collect();
        assert_eq!(downloads.len(), 1);
        let sent = &downloads[0];
        assert_eq!(sent["infos"]["book"], "book");
        assert_eq!(sent["requests"][0]["selectedFile"], "Book.cbz");
        assert_eq!(sent["requests"][0]["book"]["id"], "book");
    }

    /// The upload id the add sent to `path_end`, the last time.
    fn upload_id(setup: &Setup, path_end: &str) -> String {
        let requests = setup.fake.requests();
        let sent = (requests.iter().rev())
            .find(|r| r.path.ends_with(path_end))
            .expect("sent");
        let Some(Body::Json(body)) = &sent.body else {
            panic!("a JSON body");
        };
        body["uploadId"].as_str().expect("an upload id").to_owned()
    }

    #[tokio::test]
    async fn an_added_result_follows_its_download_and_names_its_media() {
        let setup = Setup::new(|request, mut sent| {
            let path = request.path.as_str();
            if path.ends_with("/plugins/requests/process") {
                sent.status = RsRequestStatus::FinalPublic;
                // The server forgets the upload id: the result keeps its own.
                sent.upload_id = None;
                return Some(Ok(serde_json::to_value(sent).unwrap()));
            }
            if path == "/libraries/photos/movies/film/search" {
                assert_eq!(request.query, [("spawn".to_owned(), "true".to_owned())]);
                return Some(Ok(downloading("m1")));
            }
            None
        })
        .await;
        until("events", async || setup.fake.has_event_stream()).await;
        setup.finds(vec![request("B.1080p.mkv"), request("C.720p.mkv")]);
        let sources = setup.sources(film());
        searched(&sources).await;
        let key = sources.view().ranked()[0].key.clone();
        sources.add(&key, None);
        until("added", async || {
            sources.view().result(&key).unwrap().action == SourceAction::Added
        })
        .await;
        // The server accepted it: Play Now once downloaded.
        assert_eq!(sources.view().result(&key).unwrap().media, None);
        let id = upload_id(&setup, "/film/search");

        let progress = |id: &str, current: u64| {
            serde_json::json!({"library": "photos", "progress": {
                "id": id, "total": 100, "current": current, "type": "download"
            }})
        };
        // Another download: no result moves.
        setup
            .fake
            .send_event("upload_progress", "uploadProgress", progress("other", 5));
        setup
            .fake
            .send_event("upload_progress", "uploadProgress", progress(&id, 40));
        until("downloading", async || {
            sources.view().result(&key).unwrap().upload.is_some()
        })
        .await;
        let view = sources.view();
        let upload = view.result(&key).unwrap().upload.clone().unwrap();
        assert_eq!(upload.status, UploadStatus::Downloading);
        assert_eq!(upload.progress(), Some(0.4));
        // As fields, for an app built with UniFFI.
        assert_eq!(upload.progress, Some(0.4));
        assert_eq!(upload.status_text, "Downloading · 40 bytes of 100 bytes");
        assert_eq!(upload.filename, "B.1080p.mkv", "the result's name");
        let others = (view.groups.iter()).flat_map(|g| &g.results);
        assert_eq!(others.filter(|r| r.upload.is_some()).count(), 1);

        // Downloaded: the media it became, Play Now.
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            serde_json::json!({"library": "photos", "progress": {
                "id": id, "type": "finished", "media": "m1"
            }}),
        );
        until("media", async || {
            sources.view().result(&key).unwrap().media.is_some()
        })
        .await;
        let result = sources.view().result(&key).cloned().unwrap();
        assert_eq!(result.media.as_deref(), Some("m1"));
        assert_eq!(result.action, SourceAction::Added);
        assert_eq!(result.upload.unwrap().status, UploadStatus::Added);
    }

    #[tokio::test]
    async fn a_download_failing_or_asking_for_a_file_moves_its_result() {
        let setup = Setup::new(|request, mut sent| {
            let path = request.path.as_str();
            if path.ends_with("/plugins/requests/process") {
                sent.status = RsRequestStatus::FinalPublic;
                return Some(Ok(serde_json::to_value(sent).unwrap()));
            }
            if path == "/libraries/photos/movies/film/search" {
                return Some(Ok(downloading("m1")));
            }
            None
        })
        .await;
        until("events", async || setup.fake.has_event_stream()).await;
        setup.finds(vec![request("B.1080p.mkv"), request("C.720p.mkv")]);
        let sources = setup.sources(film());
        searched(&sources).await;
        let ranked: Vec<String> = (sources.view().ranked().iter())
            .map(|r| r.key.clone())
            .collect();
        let action = |key: &str| sources.view().result(key).unwrap().action.clone();
        let ended = |id: &str, kind: Value| {
            setup.fake.send_event(
                "upload_progress",
                "uploadProgress",
                serde_json::json!({"library": "photos", "progress": {"id": id, "type": kind}}),
            );
        };

        sources.add(&ranked[0], None);
        until("added", async || action(&ranked[0]) == SourceAction::Added).await;
        ended(
            &upload_id(&setup, "/film/search"),
            serde_json::json!({"failed": "the host is down"}),
        );
        until("failed", async || {
            action(&ranked[0]) == SourceAction::Failed("the host is down".into())
        })
        .await;

        // A pack of files the server read with none chosen: the files to choose.
        sources.add(&ranked[1], None);
        until("added", async || action(&ranked[1]) == SourceAction::Added).await;
        let asked = RsRequest {
            files: Some(vec![file("sample.txt", 10), file("Film.mkv", 9000)]),
            ..request("C.720p.mkv")
        };
        ended(
            &upload_id(&setup, "/film/search"),
            serde_json::json!({"needFileSelection": asked}),
        );
        until("a file to choose", async || {
            matches!(action(&ranked[1]), SourceAction::ChooseFile(_))
        })
        .await;
        let SourceAction::ChooseFile(files) = action(&ranked[1]) else {
            unreachable!()
        };
        assert_eq!(files[0].name, "Film.mkv", "the likeliest first");
        let result = sources.view().result(&ranked[1]).cloned().unwrap();
        assert_eq!(result.upload.unwrap().status, UploadStatus::ChooseFile);
        assert_eq!(result.media, None);
    }

    fn season() -> SourceTarget {
        SourceTarget::Season {
            serie: "show".into(),
            season: 4,
        }
    }

    /// A season's sources: a torrent lists its episodes once processed, a file chosen
    /// streams; each episode's file is downloaded to it.
    async fn season_setup() -> Setup {
        season_setup_waiting(None).await
    }

    /// [`season_setup`], file `waiting` needing a service to fetch it first.
    async fn season_setup_waiting(waiting: Option<&'static str>) -> Setup {
        Setup::new(move |request, mut sent| {
            let path = request.path.as_str();
            if path.ends_with("/plugins/requests/process") {
                if waiting.is_some() && sent.selected_file.as_deref() == waiting {
                    sent.status = RsRequestStatus::RequireAdd;
                    sent.plugin_name = Some("TorBox".into());
                    return Some(Ok(serde_json::to_value(sent).unwrap()));
                }
                let torrent = (sent.filename.as_deref()).is_some_and(|f| f.ends_with(".torrent"));
                if torrent && sent.selected_file.is_none() {
                    sent.status = RsRequestStatus::NeedFileSelection;
                    sent.files = Some(vec![
                        file("Show.S04E02.mkv", 900),
                        file("Show.S04E01.mkv", 800),
                        file("sample.mkv", 10),
                        file("Show.S04E03.mkv", 700),
                    ]);
                    return Some(Ok(serde_json::to_value(sent).unwrap()));
                }
                return streams(sent);
            }
            if path.starts_with("/libraries/photos/series/show/seasons/4/episodes/") {
                return Some(Ok(downloading("added")));
            }
            None
        })
        .await
    }

    /// The episodes downloaded, with the file chosen for each, in order.
    fn saved_episodes(setup: &Setup) -> Vec<(String, String)> {
        (setup.fake.requests().iter())
            .filter_map(|r| {
                let rest = r
                    .path
                    .strip_prefix("/libraries/photos/series/show/seasons/4/")?;
                let Some(Body::Json(body)) = &r.body else {
                    panic!("a JSON body");
                };
                let chosen = body["selectedFile"].as_str().unwrap_or_default();
                Some((rest.to_owned(), chosen.to_owned()))
            })
            .collect()
    }

    #[tokio::test]
    async fn a_season_s_episodes_chosen_are_added_each_to_its_own() {
        let setup = season_setup().await;
        setup.finds(vec![request("Show.S04.1080p.torrent")]);
        let sources = setup.sources(season());
        searched(&sources).await;
        let key = sources.view().groups[0].results[0].key.clone();
        let action = || sources.view().result(&key).unwrap().action.clone();

        // Add lists the episodes it holds, in order, never picking one.
        sources.add(&key, None);
        until("listed", async || {
            matches!(action(), SourceAction::ChooseFile(_))
        })
        .await;
        let SourceAction::ChooseFile(files) = action() else {
            unreachable!()
        };
        let listed: Vec<(&str, Option<u32>)> = (files.iter())
            .map(|f| (f.name.as_str(), f.episode))
            .collect();
        assert_eq!(
            listed,
            [
                ("Show.S04E01.mkv", Some(1)),
                ("Show.S04E02.mkv", Some(2)),
                ("Show.S04E03.mkv", Some(3)),
                ("sample.mkv", None),
            ]
        );
        assert!(saved_episodes(&setup).is_empty());

        // Each one chosen goes to its episode, in order; a file without one is left out.
        let chosen = ["Show.S04E03.mkv", "sample.mkv", "Show.S04E01.mkv"].map(str::to_owned);
        sources.add_episodes(&key, &chosen);
        until("added", async || action() == SourceAction::Added).await;
        assert_eq!(
            saved_episodes(&setup),
            [
                ("episodes/1/search".to_owned(), "Show.S04E01.mkv".to_owned()),
                ("episodes/3/search".to_owned(), "Show.S04E03.mkv".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn add_best_of_a_season_adds_every_episode_of_the_best_pack() {
        let setup = season_setup().await;
        // The best quality is one episode alone: not the season, passed over.
        setup.finds(vec![
            request("Show.S04E05.2160p.mkv"),
            request("Show.S04.1080p.torrent"),
        ]);
        let sources = setup.sources(season());
        sources.add_best();
        until("added", async || {
            matches!(sources.view().best_run, BestRun::Added { .. })
        })
        .await;
        let BestRun::Added { message, .. } = sources.view().best_run else {
            unreachable!()
        };
        assert!(message.starts_with("Adding 3 episodes in "), "{message}");
        assert_eq!(
            saved_episodes(&setup),
            [
                ("episodes/1/search".to_owned(), "Show.S04E01.mkv".to_owned()),
                ("episodes/2/search".to_owned(), "Show.S04E02.mkv".to_owned()),
                ("episodes/3/search".to_owned(), "Show.S04E03.mkv".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn add_best_of_a_season_shows_an_episode_waiting_for_a_choice() {
        let setup = season_setup_waiting(Some("Show.S04E02.mkv")).await;
        setup.finds(vec![request("Show.S04.1080p.torrent")]);
        let sources = setup.sources(season());
        sources.add_best();
        until("added", async || {
            matches!(sources.view().best_run, BestRun::Added { .. })
        })
        .await;
        // Episode 1 added; episode 2 waits, its choice on the source; 3 not asked for.
        let BestRun::Added { message, key, .. } = sources.view().best_run else {
            unreachable!()
        };
        assert_eq!(
            message,
            "Adding 1 episode in 1080p to your library. Episode 2 needs a choice, shown on \
             its source: 1 episode after it not added yet."
        );
        assert!(matches!(
            sources.view().result(&key).unwrap().action,
            SourceAction::Choice(_)
        ));
        assert_eq!(
            saved_episodes(&setup),
            [("episodes/1/search".to_owned(), "Show.S04E01.mkv".to_owned())]
        );
    }

    #[tokio::test]
    async fn a_season_s_episode_waiting_for_preparation_keeps_its_episode() {
        use super::super::{add_season_files, link_to};

        // Episode 1 only as the server's listing knows it: its name says nothing.
        let setup = season_setup_waiting(Some("Pilot.mkv")).await;
        let api = setup.copy.mirror().library_api("photos").unwrap();
        let pack = request("Show.S04.1080p.torrent");
        let files = [("Pilot.mkv".to_owned(), 1)];
        let outcome = add_season_files(&api, &pack, "show", 4, &files, |_| true).await;
        let mut waiting = outcome.wait.expect("waiting").request;
        assert_eq!((waiting.season, waiting.episode), (Some(4), Some(1)));
        // What Prepare sends, linked to the season: still episode 1.
        link_to(&mut waiting, &season());
        assert_eq!((waiting.season, waiting.episode), (Some(4), Some(1)));
        assert_eq!(waiting.albums, Some(vec!["show".to_owned()]));
    }

    #[tokio::test]
    async fn a_season_s_episodes_put_back_stop_and_set_nothing() {
        let setup = season_setup().await;
        setup.finds(vec![request("Show.S04.1080p.torrent")]);
        let sources = setup.sources(season());
        searched(&sources).await;
        let key = sources.view().groups[0].results[0].key.clone();
        let action = || sources.view().result(&key).unwrap().action.clone();
        sources.add(&key, None);
        until("listed", async || {
            matches!(action(), SourceAction::ChooseFile(_))
        })
        .await;
        let chosen = ["Show.S04E01.mkv", "Show.S04E02.mkv"].map(str::to_owned);
        sources.add_episodes(&key, &chosen);
        // Cancel before it starts: no episode asked for, the result stays put back.
        sources.reset(&key);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(action(), SourceAction::Idle);
        assert!(saved_episodes(&setup).is_empty());
    }

    #[tokio::test]
    async fn a_season_s_episodes_stop_once_their_run_is_cancelled() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::super::add_season_files;

        let setup = season_setup().await;
        let api = setup.copy.mirror().library_api("photos").unwrap();
        let pack = request("Show.S04.1080p.torrent");
        let files = [1, 2, 3].map(|n| (format!("Show.S04E0{n}.mkv"), n));
        // Cancelled once episode 1 is saved: asked again before episode 2.
        let asked = AtomicUsize::new(0);
        let go_on = |_| asked.fetch_add(1, Ordering::SeqCst) < 2;
        let outcome = add_season_files(&api, &pack, "show", 4, &files, go_on).await;
        assert!(outcome.stopped);
        assert_eq!(outcome.added, 1);
        assert_eq!(
            saved_episodes(&setup),
            [("episodes/1/search".to_owned(), "Show.S04E01.mkv".to_owned())]
        );
    }

    /// The server's answer to a download in the background: the media it makes.
    fn downloading(media: &str) -> Value {
        serde_json::json!({"downloading": true, "medias": [media]})
    }

    #[cfg(feature = "uniffi")]
    mod handle {
        use std::sync::{Arc, Mutex};

        use super::super::{file, request};
        use super::{Setup, film, streams};
        use crate::app::sources::{
            SourceStream, SourcesError, SourcesHandle, SourcesListener, SourcesView,
        };
        use crate::mirror::tests::until;

        /// The app's listener: the views it was told.
        #[derive(Default)]
        struct Heard(Mutex<Vec<SourcesView>>);

        #[async_trait::async_trait]
        impl SourcesListener for Heard {
            async fn on_change(&self, view: SourcesView) -> Result<(), SourcesError> {
                self.0.lock().unwrap().push(view);
                // A slow app: changes meanwhile come in one call.
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                Ok(())
            }
        }

        impl Heard {
            fn count(&self) -> usize {
                self.0.lock().unwrap().len()
            }

            fn last(&self) -> Option<SourcesView> {
                self.0.lock().unwrap().last().cloned()
            }
        }

        /// Polls `future` on this thread, outside any runtime, as UniFFI polls an
        /// async call from the app's thread.
        fn block_on<F: std::future::Future>(future: F) -> F::Output {
            use std::pin::pin;
            use std::task::{Context, Poll, Wake, Waker};
            use std::thread::{self, Thread};

            struct Unpark(Thread);
            impl Wake for Unpark {
                fn wake(self: Arc<Self>) {
                    self.0.unpark();
                }
            }
            let waker = Waker::from(Arc::new(Unpark(thread::current())));
            let mut context = Context::from_waker(&waker);
            let mut future = pin!(future);
            loop {
                if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
                    return output;
                }
                thread::park();
            }
        }

        /// Runs `call` on a thread of the app's, outside tokio.
        async fn from_the_app<T: Send + 'static>(call: impl FnOnce() -> T + Send + 'static) -> T {
            tokio::task::spawn_blocking(move || std::thread::spawn(call).join().unwrap())
                .await
                .unwrap()
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn the_app_hears_each_change_with_the_view_and_plays_from_its_thread() {
            let setup = Setup::new(|request, sent| {
                (request.path.ends_with("/plugins/requests/process")).then(|| streams(sent))?
            })
            .await;
            let in_files = rs_plugin_common_interfaces::request::RsRequest {
                files: Some(vec![rs_plugin_common_interfaces::request::RsRequestFiles {
                    mime: Some("video/x-matroska".into()),
                    ..file("Film.mkv", 10)
                }]),
                ..request("Film.1080p.torrent")
            };
            setup.finds(vec![in_files]);
            let heard = Arc::new(Heard::default());
            let listener: Arc<dyn SourcesListener> = heard.clone();
            let copy = setup.copy.clone();
            // Made from the app's thread.
            let handle =
                from_the_app(move || SourcesHandle::new(copy, "photos", film(), listener)).await;
            until("told the results", async || {
                heard
                    .last()
                    .is_some_and(|view| !view.searching && view.groups.len() == 1)
            })
            .await;
            assert_eq!(heard.last(), Some(handle.view()), "the view as it is");
            let key = handle.view().groups[0].results[0].key.clone();

            let played = from_the_app({
                let handle = Arc::clone(&handle);
                move || block_on(handle.play(key, None))
            })
            .await;
            assert_eq!(
                played,
                Ok(Some(SourceStream {
                    url: "https://cdn.test/Film.mkv".into(),
                    name: "Film.mkv".into(),
                    mime: Some("video/x-matroska".into()),
                }))
            );

            handle.stop();
            let told = heard.count();
            handle.search_again();
            assert_eq!(handle.view(), SourcesView::default(), "stopped");
            let after = from_the_app({
                let handle = Arc::clone(&handle);
                move || block_on(handle.play_best())
            })
            .await;
            assert_eq!(after, Err(SourcesError::Stopped));
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            assert_eq!(heard.count(), told, "nothing told after stop");
        }

        /// Work of a call that never ends, and says when it started and was dropped.
        fn endless(
            started: Arc<std::sync::atomic::AtomicBool>,
            dropped: Arc<std::sync::atomic::AtomicBool>,
        ) -> impl std::future::Future<Output = crate::Result<()>> + Send + 'static {
            struct Dropped(Arc<std::sync::atomic::AtomicBool>);
            impl Drop for Dropped {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            async move {
                let _dropped = Dropped(dropped);
                started.store(true, std::sync::atomic::Ordering::SeqCst);
                std::future::pending::<()>().await;
                Ok(())
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn the_app_sets_the_quality_order_while_the_screen_is_open() {
            use crate::app::sources::{BestAction, BestRun, VideoTier};

            let setup = Setup::new(|_, _| None).await;
            setup.finds(vec![request("A.2160p.mkv"), request("B.1080p.mkv")]);
            let heard = Arc::new(Heard::default());
            let listener: Arc<dyn SourcesListener> = heard.clone();
            let handle = SourcesHandle::new(setup.copy.clone(), "photos", film(), listener);
            until("searched", async || !handle.view().searching).await;
            let quality = super::super::order(&[(VideoTier::Uhd4k, false)], &[]);
            from_the_app({
                let handle = Arc::clone(&handle);
                let quality = quality.clone();
                move || handle.set_quality(quality)
            })
            .await;
            until("told the best", async || {
                heard.last().is_some_and(|view| view.quality == quality)
            })
            .await;
            let view = heard.last().unwrap();
            assert_eq!(
                view.result(view.best.as_deref().unwrap()).unwrap().name,
                "B.1080p.mkv"
            );

            handle.set_quality(super::super::order(
                &[(VideoTier::Uhd4k, false), (VideoTier::Fhd1080p, false)],
                &[],
            ));
            let played = from_the_app({
                let handle = Arc::clone(&handle);
                move || block_on(handle.play_best())
            })
            .await;
            assert_eq!(played, Ok(None));
            assert_eq!(
                handle.view().best_run,
                BestRun::Nothing {
                    action: BestAction::Play,
                    message: "None of the 2 sources match your quality settings.".into(),
                }
            );
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_call_under_way_stops_with_the_handle_and_when_the_app_stops_waiting() {
            use std::sync::atomic::{AtomicBool, Ordering};

            let setup = Setup::new(|_, _| None).await;
            let listener: Arc<dyn SourcesListener> = Arc::new(Heard::default());
            let handle = SourcesHandle::new(setup.copy.clone(), "photos", film(), listener);

            // The app stops waiting: the work stops.
            let (started, dropped) = (
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
            );
            let waited = tokio::time::timeout(
                std::time::Duration::from_millis(100),
                handle.run({
                    let (started, dropped) = (started.clone(), dropped.clone());
                    move |_| endless(started, dropped)
                }),
            )
            .await;
            assert!(waited.is_err(), "still under way");
            assert!(started.load(Ordering::SeqCst));
            until("the work dropped", async || dropped.load(Ordering::SeqCst)).await;

            // The handle stops: the call ends as stopped, its work with it.
            let (started, dropped) = (
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
            );
            let call = from_the_app({
                let handle = Arc::clone(&handle);
                let (started, dropped) = (started.clone(), dropped.clone());
                move || block_on(handle.run(move |_| endless(started, dropped)))
            });
            let call = tokio::spawn(call);
            until("the work started", async || started.load(Ordering::SeqCst)).await;
            handle.stop();
            assert_eq!(call.await.unwrap(), Err(SourcesError::Stopped));
            assert!(dropped.load(Ordering::SeqCst));
        }
    }
}

#[test]
fn a_player_opens_web_and_file_links_not_magnet_links() {
    for url in [
        "https://cdn.test/a.mkv",
        "HTTP://cdn.test/a.mkv",
        "file:///a.mkv",
    ] {
        assert!(player_opens(url), "{url}");
    }
    for url in ["magnet:?xt=urn:btih:abc", "ftp://a.test/a.mkv", "a.mkv", ""] {
        assert!(!player_opens(url), "{url}");
    }
}

#[test]
fn a_book_picks_its_largest_book_file() {
    let files = vec![
        file("cover.jpg", 900),
        file("Book.epub", 100),
        file("Book.pdf", 500),
    ];
    let book = SourceTarget::Book("b".into());
    assert_eq!(best_file(&files, &book).as_deref(), Some("Book.pdf"));
    let sorted: Vec<(String, bool)> = (sort_files(&files, &book).into_iter())
        .map(|f| (f.name, f.matches))
        .collect();
    assert_eq!(
        sorted,
        [
            ("Book.pdf".to_owned(), true),
            ("Book.epub".to_owned(), true),
            ("cover.jpg".to_owned(), false),
        ]
    );
    assert_eq!(best_file(&[file("cover.jpg", 1)], &book), None);
    let pack = RsGroupDownload {
        group: true,
        requests: vec![request("1.jpg"), request("2.jpg")],
        ..Default::default()
    };
    let linked = pack_for(&pack, &book);
    assert_eq!(linked.infos.unwrap().book.as_deref(), Some("b"));
    assert!((linked.requests.iter()).all(|r| r.book.as_ref().map(|b| b.id.as_str()) == Some("b")));
}

#[test]
fn a_pack_of_pages_and_a_video_can_be_previewed_not_a_book_s_file() {
    use rs_plugin_common_interfaces::RsFileType;

    assert_eq!(preview_kind(&request("p1.JPG")), Some(PreviewKind::Image));
    assert_eq!(preview_kind(&request("film.mkv")), Some(PreviewKind::Video));
    assert_eq!(preview_kind(&request("book.epub")), None);
    let typed = RsRequest {
        kind: Some(RsFileType::Video),
        ..request("stream")
    };
    assert_eq!(preview_kind(&typed), Some(PreviewKind::Video));
    let by_mime = RsRequest {
        mime: Some("image/webp".into()),
        ..request("page")
    };
    assert_eq!(preview_kind(&by_mime), Some(PreviewKind::Image));
    let archive = RsRequest {
        kind: Some(RsFileType::Archive),
        ..request("pages.jpg")
    };
    assert_eq!(preview_kind(&archive), None, "its type wins");

    let mut view = SourcesView::default();
    let pages = RsGroupDownload {
        group: true,
        group_filename: Some("Chapter 1".into()),
        requests: vec![request("p1.jpg"), request("notes.txt"), request("p2.jpg")],
        ..Default::default()
    };
    let mut found = event("s", vec![request("film.mkv"), request("book.epub")], None);
    found.downloads.push(pages);
    apply(&mut view, found);
    let results = &view.groups[0].results;
    let previews = |name: &str| -> Vec<(String, PreviewKind)> {
        let result = results.iter().find(|r| r.name == name).unwrap();
        (result.previews().into_iter())
            .map(|p| (p.name, p.kind))
            .collect()
    };
    assert_eq!(
        previews("Chapter 1"),
        [
            ("p1.jpg".to_owned(), PreviewKind::Image),
            ("p2.jpg".to_owned(), PreviewKind::Image)
        ],
        "the pages, in order"
    );
    assert_eq!(
        previews("film.mkv"),
        [("film.mkv".to_owned(), PreviewKind::Video)]
    );
    assert!(previews("book.epub").is_empty());
}

#[test]
fn what_the_view_does_not_show_stays_apart_by_key() {
    let mut view = SourcesView::default();
    let mut found = Found::default();
    // Two sources find the same file: a preview of each.
    let mut loaded: Vec<String> = apply_found(
        &mut view,
        &mut found,
        event("a", vec![request("film.mkv")], Some("2")),
    )
    .into_iter()
    .map(|(preview, _)| preview.id)
    .collect();
    loaded.extend(
        apply_found(
            &mut view,
            &mut found,
            event("b", vec![request("film.mkv"), request("other.mkv")], None),
        )
        .into_iter()
        .map(|(preview, _)| preview.id),
    );
    let key = view.groups[0].results[0].key.clone();
    assert_eq!(
        found.downloads[&key].requests[0].url,
        "https://source.test/film.mkv"
    );
    assert_eq!(found.pages.get("a").map(String::as_str), Some("2"));
    assert!(!found.pages.contains_key("b"));
    let previews: Vec<String> = (view.groups.iter())
        .flat_map(|group| &group.results)
        .flat_map(|result| result.previews.iter().map(|p| p.id.clone()))
        .collect();
    assert_eq!(previews.len(), 3);
    assert_eq!(previews, loaded);
    // Its last page: no more.
    let _ = apply_found(&mut view, &mut found, event("a", vec![], None));
    assert!(!found.pages.contains_key("a"));
    assert!(!view.groups[0].has_more);
}

#[test]
fn a_persons_post_keeps_its_files_in_order_and_picks_none() {
    let files = [file("a_1.jpg", 0), file("a_2.mp4", 0), file("a_3.jpg", 0)];
    let person = SourceTarget::Person("p".into());
    let names: Vec<String> = (sort_files(&files, &person).into_iter())
        .map(|file| file.name)
        .collect();
    assert_eq!(names, ["a_1.jpg", "a_2.mp4", "a_3.jpg"]);
    assert_eq!(best_file(&files, &person), None);
    assert!(!person.plays());
}

#[test]
fn a_persons_post_shows_its_day_title_caption_and_picture() {
    use rs_plugin_common_interfaces::RsFileType;

    let post = RsRequest {
        url: "https://www.instagram.com/p/A1/".into(),
        kind: Some(RsFileType::Album),
        // 2026-12-07
        created: Some(1_796_601_600_000),
        title: Some("At the beach".into()),
        description: Some("Two pictures".into()),
        thumbnail: Some(Box::new(RsRequest::from_url(
            "https://cdn.example.com/a1_640.jpg",
        ))),
        ..Default::default()
    };
    let mut view = SourcesView::default();
    apply(&mut view, event("instagram", vec![post], None));
    let result = &view.groups[0].results[0];
    assert_eq!(result.kind, Some(RsFileType::Album));
    assert_eq!(
        result.date.as_deref(),
        Some(crate::app::text::day(1_796_601_600_000).as_str())
    );
    assert_eq!(result.title.as_deref(), Some("At the beach"));
    assert_eq!(result.description.as_deref(), Some("Two pictures"));
    assert!(result.thumb);
    assert!(
        result.previews().is_empty(),
        "an album is not previewed whole"
    );
    assert!(result.album(), "its files are: album_previews");
}

#[tokio::test]
async fn an_album_s_pictures_and_videos_are_previewed_each() {
    use std::sync::{Arc, Mutex};

    use rs_plugin_common_interfaces::RsFileType;
    use rs_plugin_common_interfaces::request::RsRequestStatus;

    use super::album_previews;
    use crate::client::{ClientOptions, RedseatClient};
    use crate::cloud::ServerToken;
    use crate::library::LibraryApi;
    use crate::test_support::FakeTransport;
    use crate::transport::Body;

    let asked = Arc::new(Mutex::new(0));
    let fake = FakeTransport::new({
        let asked = Arc::clone(&asked);
        move |request| {
            let Some(Body::Json(body)) = &request.body else {
                panic!("a JSON body");
            };
            assert_eq!(request.path, "/libraries/lib/plugins/requests/process");
            *asked.lock().unwrap() += 1;
            // The album resolves to its files, as any source of several does.
            let mut sent: RsRequest = serde_json::from_value(body.clone()).unwrap();
            sent.status = RsRequestStatus::NeedFileSelection;
            sent.files = Some(vec![
                file("a_0.jpg", 0),
                file("a_1.mp4", 0),
                file("notes.txt", 0),
            ]);
            Ok(FakeTransport::json(serde_json::to_value(&sent).unwrap()))
        }
    });
    let client = RedseatClient::new(ClientOptions::new(Arc::clone(&fake) as _));
    client.set_token(ServerToken {
        token: "t".into(),
        expires: i64::MAX,
    });
    let library = serde_json::from_value(serde_json::json!({
        "id": "lib", "name": "Photos", "source": "PathProvider", "type": "photos"
    }))
    .unwrap();
    let api = LibraryApi::new(client, library);
    let album = RsRequest {
        url: "https://www.instagram.com/p/A1/".into(),
        kind: Some(RsFileType::Album),
        thumbnail: Some(Box::new(RsRequest::from_url(
            "https://cdn.example.com/a1_320.jpg",
        ))),
        ..Default::default()
    };

    let previews = album_previews(&api, "k", album.clone()).await.unwrap();
    let shown: Vec<(&str, PreviewKind, Option<&str>, Option<&str>)> = (previews.iter())
        .map(|(preview, request)| {
            (
                preview.name.as_str(),
                preview.kind,
                request.selected_file.as_deref(),
                request.thumbnail.as_ref().map(|t| t.url.as_str()),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("a_0.jpg", PreviewKind::Image, Some("a_0.jpg"), None),
            (
                "a_1.mp4",
                PreviewKind::Video,
                Some("a_1.mp4"),
                Some("https://cdn.example.com/a1_320.jpg")
            ),
        ],
        "each picture and video, chosen by its file, the album's picture a video's stand-in"
    );
    assert_ne!(previews[0].0.id, previews[1].0.id);
    assert_eq!(
        previews[0].1.url, album.url,
        "loaded through the album's link"
    );
    assert_eq!(*asked.lock().unwrap(), 1);

    // Files its source listed already: nothing is asked.
    let listed = RsRequest {
        files: Some(vec![file("b_0.jpg", 0), file("b_1.jpg", 0)]),
        ..album
    };
    assert_eq!(album_previews(&api, "k", listed).await.unwrap().len(), 2);
    assert_eq!(*asked.lock().unwrap(), 1);
}

#[test]
fn a_link_that_says_nothing_of_what_it_is_can_be_previewed() {
    use rs_plugin_common_interfaces::RsFileType;

    use super::previewable;

    let link = RsRequest::from_url("https://host.example/d/AN4DWP4");
    assert!(
        previewable(&link),
        "a file host's page: the server reads it"
    );
    assert!(previewable(&request("clip.mp4")));
    let album = RsRequest {
        kind: Some(RsFileType::Album),
        ..link.clone()
    };
    assert!(previewable(&album));
    assert!(
        !previewable(&request("book.epub")),
        "its name says what it is"
    );
    let typed = RsRequest {
        kind: Some(RsFileType::Archive),
        ..link.clone()
    };
    assert!(!previewable(&typed), "its type says what it is");
    let by_mime = RsRequest {
        mime: Some("application/pdf".into()),
        ..link
    };
    assert!(!previewable(&by_mime), "its MIME type says what it is");
}

#[tokio::test]
async fn a_link_that_says_nothing_is_read_by_the_server_then_previewed() {
    use std::sync::{Arc, Mutex};

    use rs_plugin_common_interfaces::RsFileType;
    use rs_plugin_common_interfaces::request::RsRequestStatus;

    use super::unknown_previews;
    use crate::client::{ClientOptions, RedseatClient};
    use crate::cloud::ServerToken;
    use crate::library::LibraryApi;
    use crate::test_support::FakeTransport;
    use crate::transport::Body;

    let asked = Arc::new(Mutex::new(0));
    let fake = FakeTransport::new({
        let asked = Arc::clone(&asked);
        move |request| {
            let Some(Body::Json(body)) = &request.body else {
                panic!("a JSON body");
            };
            assert_eq!(request.path, "/libraries/lib/plugins/requests/process");
            *asked.lock().unwrap() += 1;
            let sent: RsRequest = serde_json::from_value(body.clone()).unwrap();
            // A file's page reads as its file, a folder's as its files; a page can
            // also read as its file's URL alone.
            let read = if sent.url.ends_with("/d/bare") {
                RsRequest {
                    url: "https://cdn.example/v2/clip.mp4?sig=1".into(),
                    status: RsRequestStatus::FinalPublic,
                    ..sent
                }
            } else if sent.url.ends_with("/d/file") {
                RsRequest {
                    url: "https://cdn.example/v2/abc.mp4".into(),
                    status: RsRequestStatus::FinalPublic,
                    kind: Some(RsFileType::Video),
                    mime: Some("video/mp4".into()),
                    filename: Some("Clip 1080p.mp4".into()),
                    ..sent
                }
            } else {
                RsRequest {
                    status: RsRequestStatus::NeedFileSelection,
                    mime: Some("text/html".into()),
                    files: Some(vec![file("a.mp4", 0), file("notes.txt", 0)]),
                    ..sent
                }
            };
            Ok(FakeTransport::json(serde_json::to_value(&read).unwrap()))
        }
    });
    let client = RedseatClient::new(ClientOptions::new(Arc::clone(&fake) as _));
    client.set_token(ServerToken {
        token: "t".into(),
        expires: i64::MAX,
    });
    let library = serde_json::from_value(serde_json::json!({
        "id": "lib", "name": "Photos", "source": "PathProvider", "type": "photos"
    }))
    .unwrap();
    let api = LibraryApi::new(client, library);

    let page = RsRequest {
        referer: Some("https://forum.example/".into()),
        ..RsRequest::from_url("https://host.example/d/file")
    };
    let previews = unknown_previews(&api, "k", &page).await.unwrap();
    assert_eq!(previews.len(), 1);
    let (preview, loads) = &previews[0];
    assert_eq!(
        (preview.kind, preview.name.as_str()),
        (PreviewKind::Video, "Clip 1080p.mp4"),
        "what the server read says what it is"
    );
    assert_eq!(loads.url, page.url, "loaded through the link as it was");
    assert_eq!(loads.status, page.status);
    assert_eq!(loads.referer, page.referer);

    let folder = RsRequest::from_url("https://host.example/d/folder");
    let previews = unknown_previews(&api, "k", &folder).await.unwrap();
    let shown: Vec<(&str, Option<&str>)> = (previews.iter())
        .map(|(preview, loads)| (preview.name.as_str(), loads.selected_file.as_deref()))
        .collect();
    assert_eq!(
        shown,
        [("a.mp4", Some("a.mp4"))],
        "a folder's videos and pictures, as an album's"
    );

    let bare = RsRequest::from_url("https://host.example/d/bare");
    let previews = unknown_previews(&api, "k", &bare).await.unwrap();
    let shown: Vec<(PreviewKind, &str, &str)> = (previews.iter())
        .map(|(preview, loads)| (preview.kind, preview.name.as_str(), loads.url.as_str()))
        .collect();
    assert_eq!(
        shown,
        [(
            PreviewKind::Video,
            "clip.mp4",
            "https://host.example/d/bare"
        )],
        "the name in the URL it resolved to says what it is"
    );
    assert_eq!(*asked.lock().unwrap(), 3, "each read once");
}

#[tokio::test]
async fn a_persons_post_of_several_files_asks_adds_them_all_or_the_chosen_tagged() {
    use std::sync::{Arc, Mutex};

    use rs_plugin_common_interfaces::request::RsRequestStatus;

    use super::{Several, add_chosen, add_request};
    use crate::app::sources::SourceFile;
    use crate::client::{ClientOptions, RedseatClient};
    use crate::cloud::ServerToken;
    use crate::library::LibraryApi;
    use crate::test_support::FakeTransport;
    use crate::transport::Body;
    use crate::types::media::Media;

    let added = Arc::new(Mutex::new(Vec::new()));
    let fake = FakeTransport::new({
        let added = Arc::clone(&added);
        move |request| {
            let Some(Body::Json(body)) = &request.body else {
                panic!("a JSON body");
            };
            let mut sent: RsRequest = serde_json::from_value(body.clone()).unwrap();
            Ok(match request.path.as_str() {
                // The post's link resolves to its files, then to the one chosen.
                "/libraries/lib/plugins/requests/process" => {
                    match &sent.selected_file {
                        // A post of one file.
                        None if sent.url.ends_with("/B1/") => {
                            sent.status = RsRequestStatus::NeedFileSelection;
                            sent.files = Some(vec![file("b_1.jpg", 0)]);
                        }
                        None => {
                            sent.status = RsRequestStatus::NeedFileSelection;
                            sent.files = Some(vec![file("a_1.jpg", 0), file("a_2.mp4", 0)]);
                        }
                        Some(name) => {
                            sent.status = RsRequestStatus::FinalPublic;
                            sent.url = format!("https://cdn.example.com/{name}");
                        }
                    }
                    FakeTransport::json(serde_json::to_value(&sent).unwrap())
                }
                "/libraries/lib/people/p1/search" => {
                    assert_eq!(sent.status, RsRequestStatus::FinalPublic);
                    assert_eq!(sent.people, Some(vec!["p1".to_owned()]));
                    added
                        .lock()
                        .unwrap()
                        .push((sent.url.clone(), sent.upload_id.clone()));
                    FakeTransport::json(serde_json::to_value(Media::default()).unwrap())
                }
                path => panic!("unexpected {path}"),
            })
        }
    });
    let client = RedseatClient::new(ClientOptions::new(Arc::clone(&fake) as _));
    client.set_token(ServerToken {
        token: "t".into(),
        expires: i64::MAX,
    });
    let library = serde_json::from_value(serde_json::json!({
        "id": "lib", "name": "Photos", "source": "PathProvider", "type": "photos"
    }))
    .unwrap();
    let api = LibraryApi::new(client, library);
    let post = RsRequest {
        url: "https://social.example/p/A1/".into(),
        permanent: true,
        people: Some(vec!["p1".into()]),
        upload_id: Some("u1".into()),
        ..Default::default()
    };
    let target = SourceTarget::Person("p1".into());
    let taken = || std::mem::take(&mut *added.lock().unwrap());

    // Asked: its files listed, nothing added.
    let outcome = add_request(&api, post.clone(), &target, Several::Ask)
        .await
        .unwrap();
    let super::Added::Done(SourceAction::ChooseFile(files)) = outcome else {
        panic!("its files to choose: {outcome:?}");
    };
    let names: Vec<&str> = files
        .iter()
        .map(|file: &SourceFile| file.name.as_str())
        .collect();
    assert_eq!(names, ["a_1.jpg", "a_2.mp4"]);
    assert!(taken().is_empty());

    // All, without asking.
    let outcome = add_request(&api, post.clone(), &target, Several::All)
        .await
        .unwrap();
    assert!(matches!(outcome, super::Added::Done(SourceAction::Added)));
    assert_eq!(
        taken(),
        [
            (
                "https://cdn.example.com/a_1.jpg".to_owned(),
                Some("u1".to_owned())
            ),
            ("https://cdn.example.com/a_2.mp4".to_owned(), None)
        ],
        "each its own download: the first followed by the result, the other's id the server's"
    );

    // The one chosen.
    let outcome = add_chosen(&api, post, &["a_2.mp4".to_owned()], &target)
        .await
        .unwrap();
    assert!(matches!(outcome, super::Added::Done(SourceAction::Added)));
    assert_eq!(
        taken(),
        [(
            "https://cdn.example.com/a_2.mp4".to_owned(),
            Some("u1".to_owned())
        )]
    );

    // A post of one file: added without asking.
    let single = RsRequest {
        url: "https://social.example/p/B1/".into(),
        people: Some(vec!["p1".into()]),
        ..Default::default()
    };
    let outcome = add_request(&api, single, &target, Several::Ask)
        .await
        .unwrap();
    assert!(matches!(outcome, super::Added::Done(SourceAction::Added)));
    assert_eq!(taken().len(), 1);
}

#[test]
fn a_source_says_when_its_first_page_was_read() {
    let mut view = SourcesView::default();
    let read = |name: &str, checked| SseLookupSearchEvent {
        checked,
        ..event("ig", vec![request(name)], Some("next"))
    };
    apply(&mut view, read("a.jpg", Some(1000)));
    apply(&mut view, read("b.jpg", Some(2000)));
    assert_eq!(view.groups[0].results.len(), 2);
    assert_eq!(view.groups[0].checked, Some(1000));
    // A server that keeps nothing.
    let mut view = SourcesView::default();
    apply(&mut view, read("a.jpg", None));
    assert_eq!(view.groups[0].checked, None);
}

#[test]
fn a_post_the_library_has_is_found_added() {
    let mut event = event("Photos", vec![request("new.jpg"), request("had.jpg")], None);
    event.downloads = (event.results.drain(..))
        .map(|result| RsGroupDownload {
            in_library: result.request.filename.as_deref() == Some("had.jpg"),
            requests: vec![result.request],
            ..Default::default()
        })
        .collect();
    let mut view = SourcesView::default();
    apply(&mut view, event);
    let actions: Vec<_> = (view.groups[0].results.iter())
        .map(|result| (result.name.as_str(), result.action.clone()))
        .collect();
    assert_eq!(
        actions,
        [
            ("new.jpg", SourceAction::Idle),
            ("had.jpg", SourceAction::Added)
        ]
    );
}

#[test]
fn a_persons_media_are_found_in_a_photos_library_one_can_add_to() {
    use super::person_media;
    use crate::types::library::{LibraryRole, LibraryType, ServerLibraryForRead};

    let library = |kind, roles, crypt| ServerLibraryForRead {
        kind,
        roles,
        crypt,
        ..Default::default()
    };
    assert!(person_media(&library(LibraryType::Photos, None, None)));
    let writer = Some(vec![LibraryRole::Write]);
    assert!(person_media(&library(LibraryType::Photos, writer, None)));
    let reader = Some(vec![LibraryRole::Read]);
    assert!(!person_media(&library(LibraryType::Photos, reader, None)));
    assert!(!person_media(&library(
        LibraryType::Photos,
        None,
        Some(true)
    )));
    assert!(!person_media(&library(LibraryType::Movies, None, None)));
}

#[tokio::test]
async fn a_private_source_plays_its_processed_request_as_it_is() {
    use std::sync::Arc;

    use rs_plugin_common_interfaces::request::{
        RsManifestKind, RsRequestManifest, RsRequestStatus,
    };

    use super::{Playable_, resolve_url};
    use crate::client::{ClientOptions, RedseatClient};
    use crate::cloud::ServerToken;
    use crate::library::LibraryApi;
    use crate::test_support::FakeTransport;
    use crate::transport::Body;

    let manifest = RsRequestManifest {
        kind: RsManifestKind::Dash,
        data: Some("<MPD/>".into()),
        fallback: Some("https://cdn.source.test/720.mp4".into()),
    };
    let processed = {
        let manifest = manifest.clone();
        move |mut sent: RsRequest| {
            sent.status = RsRequestStatus::FinalPrivate;
            sent.manifest = Some(manifest.clone());
            sent.headers = Some(vec![("User-Agent".into(), "Mozilla/5.0".into())]);
            sent
        }
    };
    let fake = FakeTransport::new(move |request| {
        let Some(Body::Json(body)) = &request.body else {
            panic!("a JSON body");
        };
        let sent: RsRequest = serde_json::from_value(body.clone()).unwrap();
        Ok(match request.path.as_str() {
            "/libraries/lib/plugins/requests/process" => {
                FakeTransport::json(serde_json::to_value(processed(sent)).unwrap())
            }
            // The processed request itself, never its link alone.
            "/libraries/lib/plugins/requests/sharetoken" => {
                assert_eq!(sent.status, RsRequestStatus::FinalPrivate);
                assert!(sent.manifest.is_some() && sent.headers.is_some());
                FakeTransport::bytes(b"share".to_vec())
            }
            path => panic!("unexpected {path}"),
        })
    });
    fake.set_base_url("http://fake.test");
    let client = RedseatClient::new(ClientOptions::new(Arc::clone(&fake) as _));
    client.set_token(ServerToken {
        token: "t".into(),
        expires: i64::MAX,
    });
    let library = serde_json::from_value(serde_json::json!({
        "id": "lib", "name": "Videos", "source": "PathProvider", "type": "photos"
    }))
    .unwrap();
    let api = LibraryApi::new(client, library);
    let request = RsRequest {
        status: RsRequestStatus::Unprocessed,
        ..request("post")
    };
    let Playable_::Play(stream) = resolve_url(request, &api, &SourceTarget::Movie("film".into()))
        .await
        .unwrap()
    else {
        panic!("not played");
    };
    assert_eq!(
        stream.url,
        "http://fake.test/libraries/lib/plugins/requests/shared/stream?sharetoken=share"
    );
    let shared = fake.requests().pop().unwrap();
    let Some(Body::Json(sent)) = &shared.body else {
        panic!("a JSON body");
    };
    let sent: RsRequest = serde_json::from_value(sent.clone()).unwrap();
    assert_eq!(sent.manifest, Some(manifest));
}
