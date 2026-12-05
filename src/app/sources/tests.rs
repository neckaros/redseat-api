//! The gallery's rules (`source-ranking.test.ts`, `source-selection.test.ts`) and how
//! a search's events group.

use rs_plugin_common_interfaces::lookup::{RsLookupMatchType, SseLookupSearchEvent};
use rs_plugin_common_interfaces::request::{RsGroupDownload, RsRequest, RsRequestFiles};
use rs_plugin_common_interfaces::video::{RsAudio, RsResolution};

use super::{
    AudioTier, SourceAction, SourcesView, VideoTier, apply, audio_tiers, best_file, display_name,
    file_episode, pack_for, sort_files, source_label, video_tier,
};
use crate::app::catalog::Playable;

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
    assert_eq!(best.badges, ["4K", "Dolby Vision", "Atmos", "5.1"]);
    let cached = view.ranked()[3];
    assert!(cached.instant);
    assert_eq!(cached.quality, "1080p · Dolby Digital Plus");
    assert_eq!(cached.details, "1 bytes");
    assert_eq!(view.groups[0].name, "Jackett Lookup");
    assert_eq!(view.summary, "7 results from 1 source");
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
    let pack = &view.groups[1].results[0];
    assert!(pack.pack);
    assert_eq!(
        (pack.name.as_str(), pack.details.as_str()),
        ("Season 1", "2.0 MB · 2 files")
    );
    assert_eq!(pack.action, SourceAction::Idle);
    // Packs are never the best: they are added whole.
    assert_eq!(view.ranked().len(), 1);
}

#[test]
fn names_a_source_and_its_result() {
    assert_eq!(source_label("jackett_lookup"), "Jackett Lookup");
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
    let episode = |number| Playable::Episode {
        serie: "s".into(),
        season: 1,
        number,
    };
    assert_eq!(
        best_file(&files, &episode(2)).as_deref(),
        Some("Show.S01E02.mkv")
    );
    assert_eq!(best_file(&files, &episode(3)), None);
    let movie = Playable::Movie("m".into());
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
    let episode = Playable::Episode {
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
fn links_a_pack_to_its_episode() {
    let pack = RsGroupDownload {
        group: true,
        requests: vec![request("a.mkv"), request("b.mkv")],
        ..Default::default()
    };
    let target = Playable::Episode {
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
    let movie = pack_for(&pack, &Playable::Movie("film".into()));
    assert_eq!(movie.infos.unwrap().movie.as_deref(), Some("film"));
}

#[tokio::test]
async fn picks_a_file_the_server_lists_only_once_processed() {
    use std::sync::Arc;

    use rs_plugin_common_interfaces::request::RsRequestStatus;

    use super::add_request;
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
        Ok(match request.path.as_str() {
            "/libraries/lib/plugins/requests/permanent" => {
                sent.permanent = true;
                FakeTransport::json(serde_json::to_value(&sent).unwrap())
            }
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
    let action = add_request(&api, request, &Playable::Movie("film".into()))
        .await
        .unwrap();
    assert_eq!(action, SourceAction::Added);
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
            let sources = Sources::new(copy, "photos", Playable::Movie("film".into()), move || {
                *heard.lock().unwrap() += 1;
                if tokio::runtime::Handle::try_current().is_err() {
                    *outside.lock().unwrap() += 1;
                }
            });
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
async fn a_source_prepared_first_names_the_title_it_joins() {
    use std::sync::Arc;

    use rs_plugin_common_interfaces::domain::request_processing::RsRequestProcessing;
    use rs_plugin_common_interfaces::request::RsRequestStatus;

    use super::add_request;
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
            "/libraries/lib/plugins/requests/permanent" => {
                let mut sent: RsRequest = serde_json::from_value(body.clone()).unwrap();
                sent.permanent = true;
                sent.status = RsRequestStatus::RequireAdd;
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

    let movie = Playable::Movie("film".into());
    let action = add_request(&api, request("Film.torrent"), &movie).await;
    assert_eq!(action.unwrap(), SourceAction::Preparing);
    assert_eq!(sent_to_prepare().movie.as_deref(), Some("film"));

    let episode = Playable::Episode {
        serie: "show".into(),
        season: 1,
        number: 2,
    };
    let action = add_request(&api, request("Show.S01E02.torrent"), &episode).await;
    assert_eq!(action.unwrap(), SourceAction::Preparing);
    let sent = sent_to_prepare();
    assert_eq!(sent.albums, Some(vec!["show".to_owned()]));
    assert_eq!((sent.season, sent.episode), (Some(1), Some(2)));
}
