//! The player's rules, with the TV app's tests (`apps/tv/src/player/__tests__`).

use serde_json::json;

use super::{PlayFile, episode_after, is_watched_at};
use crate::app::catalog::{EpisodeRow, EpisodeSummary, Playable};
use crate::library::MediaItem;
use crate::types::episode::Episode;

/// Episode `number` of `season` of "show", with a file or not.
fn row(season: u32, number: u32, available: bool) -> EpisodeRow {
    let episode = Episode {
        serie: "show".into(),
        season,
        number,
        ..Default::default()
    };
    EpisodeRow {
        episode: EpisodeSummary::from(&episode),
        name: format!("{number}. Episode {number}"),
        details: String::new(),
        overview: None,
        imdb: None,
        runtime: None,
        watched: false,
        progress: None,
        upcoming: false,
        available,
        next: false,
        play: None,
    }
}

fn after(rows: &[EpisodeRow], season: u32, number: u32) -> Option<(u32, u32)> {
    episode_after(rows, season, number).map(|row| (row.episode.season, row.episode.number))
}

fn episode(number: u32) -> Playable {
    Playable::Episode {
        serie: "show".into(),
        season: 1,
        number,
    }
}

fn video(fields: serde_json::Value) -> MediaItem {
    let mut media = json!({"id": "v", "name": "v.mkv", "type": "video",
        "mimetype": "video/x-matroska"});
    for (field, value) in fields.as_object().unwrap() {
        media[field] = value.clone();
    }
    serde_json::from_value(media).unwrap()
}

#[test]
fn the_next_episode_has_a_file_across_seasons() {
    let rows = [
        row(1, 2, true),
        row(0, 1, true),
        row(2, 1, true),
        row(1, 1, true),
        row(1, 3, false),
        row(0, 2, true),
    ];
    assert_eq!(after(&rows, 1, 1), Some((1, 2)));
    assert_eq!(after(&rows, 1, 2), Some((2, 1)), "S1E3 has no file");
    assert_eq!(after(&rows, 2, 1), None, "never into the specials");
}

#[test]
fn a_special_is_followed_by_the_next_special() {
    let rows = [row(1, 1, true), row(0, 1, true), row(0, 2, true)];
    assert_eq!(after(&rows, 0, 1), Some((0, 2)));
    assert_eq!(
        after(&rows, 0, 2),
        None,
        "never back to the regular seasons"
    );
}

#[test]
fn the_next_episode_comes_after_the_last_a_file_covers() {
    let file = video(json!({"relations": {"series": [
        {"id": "show", "season": 1, "episode": 1, "episodeTo": 2}
    ]}}));
    let covers = PlayFile::new(&file, &episode(1), false).covers;
    assert_eq!(covers, [episode(1), episode(2)]);
    let rows = [row(1, 1, true), row(1, 2, true), row(1, 3, true)];
    let Some(Playable::Episode { season, number, .. }) = covers.last() else {
        panic!("an episode");
    };
    assert_eq!(after(&rows, *season, *number), Some((1, 3)));

    // From the episode asked to the last: a file of 1 to 3 played as 2.
    let file = video(json!({"relations": {"series": [
        {"id": "show", "season": 1, "episode": 1, "episodeTo": 3}
    ]}}));
    let covers = PlayFile::new(&file, &episode(2), false).covers;
    assert_eq!(covers, [episode(2), episode(3)]);
    // A file of one episode, or a range ending before it.
    let file = video(json!({"relations": {"series": [
        {"id": "show", "season": 1, "episode": 3, "episodeTo": 1}
    ]}}));
    assert_eq!(
        PlayFile::new(&file, &episode(3), false).covers,
        [episode(3)]
    );
    // Another season's or show's link counts for nothing.
    let file = video(json!({"relations": {"series": [
        {"id": "show", "season": 2, "episode": 3, "episodeTo": 5},
        {"id": "other", "season": 1, "episode": 3, "episodeTo": 5}
    ]}}));
    assert_eq!(
        PlayFile::new(&file, &episode(3), false).covers,
        [episode(3)]
    );
    let movie = Playable::Movie("film".into());
    assert_eq!(PlayFile::new(&file, &movie, false).covers, [movie]);
}

#[test]
fn a_file_says_what_a_player_needs() {
    let file = video(json!({"size": 1_000, "duration": 2_520, "width": 3_840,
        "height": 2_160, "fps": 23.976, "colorSpace": "bt2020nc", "vcodecs": ["hevc"],
        "acodecs": ["eac3", "aac"], "achan": [6, 2]}));
    let read = PlayFile::new(&file, &Playable::Movie("film".into()), false);
    assert_eq!(
        read,
        PlayFile {
            id: "v".into(),
            name: "v.mkv".into(),
            mimetype: "video/x-matroska".into(),
            size: Some(1_000),
            duration: Some(2_520),
            width: Some(3_840),
            height: Some(2_160),
            fps: Some(23.976),
            color_space: Some("bt2020nc".into()),
            vcodecs: vec!["hevc".into()],
            acodecs: vec!["eac3".into(), "aac".into()],
            achan: vec![6, 2],
            encrypted: false,
            covers: vec![Playable::Movie("film".into())],
        }
    );
    // Encrypted: by its IV, or its library.
    let target = Playable::Movie("film".into());
    assert!(PlayFile::new(&video(json!({"iv": "abc"})), &target, false).encrypted);
    assert!(PlayFile::new(&video(json!({})), &target, true).encrypted);
}

#[test]
fn a_video_is_watched_past_watched_at_of_a_known_length() {
    assert!(!is_watched_at(0, 0), "no length");
    assert!(!is_watched_at(899, 1000));
    assert!(is_watched_at(900, 1000));
    assert!(is_watched_at(1000, 1000));
}

#[cfg(feature = "sqlite")]
mod playback {
    use serde_json::json;

    use crate::app::ServerCopy;
    use crate::app::catalog::Playable;
    use crate::app::catalog::queries::tests::{copy_of, library};
    use crate::app::player::Playback;
    use crate::mirror::Changes;
    use crate::mirror::tests::TempDir;
    use crate::types::ItemWithRelations;
    use crate::types::episode::Episode;
    use crate::types::serie::Serie;

    fn episode(number: u32) -> Playable {
        super::episode(number)
    }

    /// A show of three episodes: a file of episodes 1 and 2, and one of episode 1.
    async fn show(dir: &TempDir) -> ServerCopy {
        let mut changes = Changes::default();
        changes.series.push(ItemWithRelations {
            item: Serie {
                id: "show".into(),
                name: "Show".into(),
                ..Default::default()
            },
            relations: None,
        });
        for number in 1..=3 {
            changes.episodes.push(Episode {
                serie: "show".into(),
                season: 1,
                number,
                ..Default::default()
            });
        }
        let file = |id: &str, to: u32| {
            serde_json::from_value(json!({"id": id, "name": format!("{id}.mkv"),
                "type": "video", "mimetype": "video/x-matroska", "added": 1, "created": 1,
                "modified": 1, "relations": {"series": [
                    {"id": "show", "season": 1, "episode": 1, "episodeTo": to}]}}))
            .expect("a media")
        };
        changes.medias = vec![file("double", 2), file("single", 1)];
        copy_of(
            dir,
            "server",
            vec![(library("shows", "shows", false), changes)],
        )
        .await
    }

    /// Episodes 1 to 3: watched, and where episode 1 resumes.
    async fn state(copy: &ServerCopy) -> (Vec<bool>, Option<u64>) {
        let mut episodes = copy
            .episodes("shows", Some("show"))
            .await
            .expect("episodes");
        episodes.sort_by_key(|e| e.number);
        let watched = episodes.iter().map(|e| e.watched.is_some()).collect();
        (watched, episodes[0].progress)
    }

    #[tokio::test]
    async fn a_file_marks_what_it_covers_watched_once_each_time_it_ends() {
        let dir = TempDir::new();
        let copy = show(&dir).await;
        let playback = copy
            .playback("shows", &episode(1))
            .await
            .expect("a playback");
        assert_eq!(playback.covers("double"), [episode(1), episode(2)]);

        // Before the end: where it resumes.
        assert!(!playback.report("double", 100, 1000).await.unwrap());
        assert_eq!(state(&copy).await, (vec![false, false, false], Some(100)));
        // Past the end: both episodes of the file, once.
        assert!(playback.report("double", 950, 1000).await.unwrap());
        assert_eq!(state(&copy).await.0, [true, true, false]);
        assert!(!playback.report("double", 990, 1000).await.unwrap());
        assert!(!playback.clone().report("double", 1000, 1000).await.unwrap());
        // A rewind saves where it is, then the end marks it again.
        assert!(!playback.report("double", 300, 1000).await.unwrap());
        assert!(playback.report("double", 960, 1000).await.unwrap());
        // Another version before its end saves the title's position, then the first
        // one's end marks it again.
        assert!(!playback.report("single", 200, 1000).await.unwrap());
        assert!(playback.report("double", 990, 1000).await.unwrap());
        // The other version past its end: the episode asked alone. Both stay marked,
        // whichever reports, until a report before the end.
        assert!(playback.report("single", 1000, 1000).await.unwrap());
        assert!(!playback.report("double", 1000, 1000).await.unwrap());
        assert!(!playback.clone().report("single", 1000, 1000).await.unwrap());
    }

    #[tokio::test]
    async fn a_report_dropped_while_marking_lets_the_next_one_mark() {
        let dir = TempDir::new();
        let copy = show(&dir).await;
        let playback = copy
            .playback("shows", &episode(1))
            .await
            .expect("a playback");
        // Dropped before it ran: nothing marked, nothing reserved.
        drop(playback.report("double", 1000, 1000));
        // Dropped once it started (its first poll), before the end of its work.
        let mut report = Box::pin(playback.report("double", 1000, 1000));
        let waker = std::task::Waker::noop();
        let polled = (report.as_mut()).poll(&mut std::task::Context::from_waker(waker));
        assert!(polled.is_pending(), "stopped midway");
        drop(report);
        assert!(playback.report("double", 1000, 1000).await.unwrap());
        assert_eq!(state(&copy).await.0, [true, true, false]);
    }

    #[tokio::test]
    async fn a_file_not_in_the_copy_covers_the_title_alone() {
        let dir = TempDir::new();
        let copy = show(&dir).await;
        let playback = Playback::new(copy.clone(), "shows", episode(2), &[]);
        assert_eq!(playback.target(), &episode(2));
        assert_eq!(
            playback.covers("source:https://example.com/e2.mkv"),
            [episode(2)]
        );
        assert!(playback.report("source:x", 1000, 1000).await.unwrap());
        assert_eq!(state(&copy).await.0, [false, true, false]);
    }
}
