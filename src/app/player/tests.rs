//! The player's rules, with the TV app's tests (`apps/tv/src/player/__tests__`).

use serde_json::json;

use super::{PlayFile, episode_after};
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
