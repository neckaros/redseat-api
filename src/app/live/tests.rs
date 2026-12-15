//! Live TV, with the TV app's tests (`apps/tv/src/live/__tests__/channels.test.ts`).

use super::{default_quality, sort_qualities};

fn names(qualities: &[&str]) -> Vec<String> {
    qualities.iter().map(|q| (*q).to_owned()).collect()
}

#[test]
fn the_best_quality_comes_first_and_unknown_names_last() {
    assert_eq!(
        sort_qualities(names(&["SD", "Backup", "hd", "4K", "FHD"])),
        names(&["4K", "FHD", "hd", "SD", "Backup"])
    );
}

#[test]
fn a_backup_comes_after_the_main_stream_of_its_level() {
    assert_eq!(
        sort_qualities(names(&["HD BKP", "HEVC", "FHD BKP", "HD", "FHD"])),
        names(&["FHD", "FHD BKP", "HD", "HD BKP", "HEVC"])
    );
}

#[test]
fn a_channel_plays_the_preferred_quality_when_it_has_it() {
    let all = names(&["SD", "HD", "FHD", "4K"]);
    assert_eq!(default_quality(&all, "FHD").as_deref(), Some("FHD"));
    assert_eq!(default_quality(&all, "4K").as_deref(), Some("4K"));
}

#[test]
fn else_the_best_under_it() {
    let quality = |qualities: &[&str], preferred| default_quality(&names(qualities), preferred);
    assert_eq!(quality(&["SD", "HD", "FHD"], "4K").as_deref(), Some("FHD"));
    assert_eq!(quality(&["LOW", "SD", "4K"], "HD").as_deref(), Some("SD"));
    // UHD is 4K.
    assert_eq!(quality(&["UHD", "FHD"], "4K").as_deref(), Some("UHD"));
}

#[test]
fn else_the_closest_above_it() {
    assert_eq!(
        default_quality(&names(&["4K", "FHD"]), "SD").as_deref(),
        Some("FHD")
    );
}

#[test]
fn above_it_the_main_stream_of_the_closest_level_plays() {
    let quality = |qualities: &[&str]| default_quality(&names(qualities), "SD");
    assert_eq!(quality(&["FHD", "FHD BKP"]).as_deref(), Some("FHD"));
    assert_eq!(quality(&["4K", "FHD BKP", "FHD"]).as_deref(), Some("FHD"));
}

#[test]
fn the_main_stream_plays_before_its_backup() {
    assert_eq!(
        default_quality(&names(&["HD BKP", "HD"]), "HD").as_deref(),
        Some("HD")
    );
}

#[test]
fn an_unknown_level_plays_only_when_there_is_nothing_else() {
    let quality = |qualities: &[&str]| default_quality(&names(qualities), "4K");
    assert_eq!(quality(&["HEVC", "SD"]).as_deref(), Some("SD"));
    assert_eq!(quality(&["HEVC"]).as_deref(), Some("HEVC"));
    assert_eq!(quality(&[]), None);
}

#[test]
fn an_unknown_preference_is_the_best() {
    let all = names(&["SD", "HD", "FHD", "4K"]);
    assert_eq!(default_quality(&all, "8K").as_deref(), Some("4K"));
}

#[cfg(feature = "sqlite")]
mod copy {
    use serde_json::json;

    use crate::app::ServerCopy;
    use crate::app::catalog::queries::tests::{copy_of, library};
    use crate::app::live::{ALL_CHANNELS, LiveGroup};
    use crate::mirror::tests::TempDir;
    use crate::mirror::{Changes, ItemImage};
    use crate::types::channel::Channel;
    use crate::types::tag::Tag;

    fn channel(
        id: &str,
        name: &str,
        number: Option<i32>,
        tags: &[&str],
        qualities: &[&str],
    ) -> Channel {
        serde_json::from_value(json!({
            "id": id, "name": name, "channelNumber": number, "modified": 7, "posterv": 2,
            "tags": tags,
            "variants": qualities.iter().enumerate().map(|(i, q)| json!({
                "id": format!("{id}-{i}"), "channelRef": id, "quality": q,
                "streamUrl": format!("http://streams/{id}/{i}")})).collect::<Vec<_>>(),
        }))
        .expect("a channel")
    }

    fn tag(id: &str, name: &str, generated: bool) -> Tag {
        serde_json::from_value(json!({"id": id, "name": name, "generated": generated,
            "path": format!("/{name}"), "modified": 1, "added": 1}))
        .expect("a tag")
    }

    async fn live(dir: &TempDir) -> ServerCopy {
        let changes = Changes {
            channels: vec![
                channel("c1", "zed", None, &["news"], &["HD", "FHD", "HD"]),
                channel("c2", "TF1", Some(1), &["fr", "mine"], &["SD"]),
                channel("c3", "arte", None, &["fr"], &[]),
                channel("c4", "France 2", Some(2), &["fr", "gone"], &["4K"]),
            ],
            tags: vec![
                tag("fr", "France", true),
                tag("news", "Actu", true),
                tag("mine", "Zapping", false),
                tag("empty", "Empty", true),
            ],
            ..Default::default()
        };
        let movies = Changes {
            channels: vec![channel("x", "Not live", None, &[], &[])],
            ..Default::default()
        };
        copy_of(
            dir,
            "server",
            vec![
                (library("live", "iptv", false), changes),
                (library("movies", "movies", false), movies),
            ],
        )
        .await
    }

    #[tokio::test]
    async fn groups_are_every_channel_then_the_users_then_the_playlists_by_name() {
        let dir = TempDir::new();
        let copy = live(&dir).await;
        let groups = copy.live_groups("live").await.expect("groups");
        let group = |group: Option<&str>, name: &str, count| LiveGroup {
            library: "live".into(),
            group: group.map(str::to_owned),
            name: name.into(),
            count,
        };
        // A tag no channel has is left out, and so is one the copy does not have.
        assert_eq!(
            groups,
            [
                group(None, ALL_CHANNELS, 4),
                group(Some("mine"), "Zapping", 1),
                group(Some("news"), "Actu", 1),
                group(Some("fr"), "France", 3),
            ]
        );
        assert!(copy.live_groups("movies").await.expect("none").is_empty());
    }

    #[tokio::test]
    async fn channels_are_numbered_first_then_by_name_with_their_qualities_best_first() {
        let dir = TempDir::new();
        let copy = live(&dir).await;
        let all = copy.live_channels("live", None).await.expect("channels");
        let ids: Vec<&str> = all.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["c2", "c4", "c3", "c1"]);
        let zed = &all[3];
        assert_eq!(zed.qualities, ["FHD", "HD"]);
        assert_eq!(zed.number, None);
        assert_eq!(
            zed.logo,
            ItemImage::Channel {
                id: "c1".into(),
                version: "2.7".into()
            }
        );
        assert!(all[2].qualities.is_empty());

        let france = copy.live_channels("live", Some("fr")).await.expect("fr");
        let ids: Vec<&str> = france.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["c2", "c4", "c3"]);
        assert!(
            copy.live_channels("movies", None)
                .await
                .expect("none")
                .is_empty()
        );
    }
}
