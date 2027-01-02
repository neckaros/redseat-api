//! Typed server events. The names are the server's and the TS client's
//! (`sse-types.ts`, `client.ts` `createEventStream`); the payloads are the shared types.

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::transport::RawEvent;
use crate::types::{
    backup::{BackupFileProgress, BackupMessage, RestoreStatus},
    blocker::BlockersMessage,
    book::BooksMessage,
    channel::ChannelMessage,
    embedding::EmbeddingProgressMessage,
    episode::EpisodesMessage,
    library::{LibrarySocketMessage, LibraryStatusMessage},
    media::{ConvertMessage, MediasMessage, UploadProgressMessage},
    media_progress::MediasProgressMessage,
    media_rating::MediasRatingMessage,
    movie::MoviesMessage,
    person::PeopleMessage,
    person_follow::{PersonFollowsMessage, PersonQueueMessage},
    request_processing::RequestProcessingMessage,
    serie::SeriesMessage,
    tag::TagMessage,
    tagging::TaggingProgressMessage,
    view_progress::ViewProgress,
    watched::{Unwatched, Watched},
};

/// An event of the server's `/sse` stream.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ServerEvent {
    /// `library`: the library as the user sees it, like
    /// [`crate::ServerApi::get_libraries`] gives it.
    Library(LibrarySocketMessage),
    /// `library-status`.
    LibraryStatus(LibraryStatusMessage),
    /// `medias`.
    Medias(MediasMessage),
    /// `upload_progress`.
    UploadProgress(UploadProgressMessage),
    /// `convert_progress`.
    ConvertProgress(ConvertMessage),
    /// `episodes`.
    Episodes(EpisodesMessage),
    /// `series`.
    Series(SeriesMessage),
    /// `movies`.
    Movies(MoviesMessage),
    /// `books`.
    Books(BooksMessage),
    /// `people`.
    People(PeopleMessage),
    /// `tags`.
    Tags(TagMessage),
    /// `channels`.
    Channels(ChannelMessage),
    /// `backups`. Boxed: the largest payload by far.
    Backups(Box<BackupMessage>),
    /// `backups-files`.
    BackupsFiles(BackupFileProgress),
    /// `restores`: how the restore of a backup, or of a library from its backups, goes.
    Restores(RestoreStatus),
    /// `watched`.
    Watched(Watched),
    /// `unwatched`.
    Unwatched(Unwatched),
    /// `view_progress`.
    ViewProgress(ViewProgress),
    /// `request_processing`.
    RequestProcessing(RequestProcessingMessage),
    /// `media_progress`: a user's playback position in a media changed.
    MediaProgress(MediasProgressMessage),
    /// `media_rating`: a user's rating of a media (or another element) changed.
    MediaRating(MediasRatingMessage),
    /// `embedding_progress`: a background embedding pass over a library advanced.
    EmbeddingProgress(EmbeddingProgressMessage),
    /// `tagging_progress`: a background tagging pass of one model over a library
    /// advanced.
    TaggingProgress(TaggingProgressMessage),
    /// `person_follows`: people followed on a lookup plugin, followed, unfollowed or
    /// checked (with the medias a check added).
    PersonFollows(PersonFollowsMessage),
    /// `person_queue`: the people import queue changed: items queued, being imported
    /// or failing to (`Updated`), imported or dismissed (`Deleted`).
    PersonQueue(PersonQueueMessage),
    /// `blockers`: something only a person can do (an anti-bot check, a sign-in) met
    /// by the server's work: opened (`Added`), its waiting work changed (`Updated`),
    /// solved or dismissed (`Deleted`). To the server's admins only.
    Blockers(BlockersMessage),
    /// Any other event, with its payload unwrapped but not typed: events newer than
    /// this crate.
    Other { name: String, data: Value },
}

/// Event names, as the server sends them.
pub mod names {
    pub const HEARTBEAT: &str = "heartbeat";
    pub const LIBRARY: &str = "library";
    pub const LIBRARY_STATUS: &str = "library-status";
    pub const MEDIAS: &str = "medias";
    pub const UPLOAD_PROGRESS: &str = "upload_progress";
    pub const CONVERT_PROGRESS: &str = "convert_progress";
    pub const EPISODES: &str = "episodes";
    pub const SERIES: &str = "series";
    pub const MOVIES: &str = "movies";
    pub const BOOKS: &str = "books";
    pub const PEOPLE: &str = "people";
    pub const TAGS: &str = "tags";
    pub const CHANNELS: &str = "channels";
    pub const BACKUPS: &str = "backups";
    pub const BACKUPS_FILES: &str = "backups-files";
    pub const RESTORES: &str = "restores";
    pub const MEDIA_PROGRESS: &str = "media_progress";
    pub const MEDIA_RATING: &str = "media_rating";
    pub const WATCHED: &str = "watched";
    pub const UNWATCHED: &str = "unwatched";
    pub const VIEW_PROGRESS: &str = "view_progress";
    pub const REQUEST_PROCESSING: &str = "request_processing";
    pub const EMBEDDING_PROGRESS: &str = "embedding_progress";
    pub const TAGGING_PROGRESS: &str = "tagging_progress";
    pub const PERSON_FOLLOWS: &str = "person_follows";
    pub const PERSON_QUEUE: &str = "person_queue";
    pub const BLOCKERS: &str = "blockers";
}

impl ServerEvent {
    /// The event name, as the server sends it (`medias`, `library-status`...).
    pub fn name(&self) -> &str {
        use names::*;
        match self {
            ServerEvent::Library(_) => LIBRARY,
            ServerEvent::LibraryStatus(_) => LIBRARY_STATUS,
            ServerEvent::Medias(_) => MEDIAS,
            ServerEvent::UploadProgress(_) => UPLOAD_PROGRESS,
            ServerEvent::ConvertProgress(_) => CONVERT_PROGRESS,
            ServerEvent::Episodes(_) => EPISODES,
            ServerEvent::Series(_) => SERIES,
            ServerEvent::Movies(_) => MOVIES,
            ServerEvent::Books(_) => BOOKS,
            ServerEvent::People(_) => PEOPLE,
            ServerEvent::Tags(_) => TAGS,
            ServerEvent::Channels(_) => CHANNELS,
            ServerEvent::Backups(_) => BACKUPS,
            ServerEvent::BackupsFiles(_) => BACKUPS_FILES,
            ServerEvent::Restores(_) => RESTORES,
            ServerEvent::Watched(_) => WATCHED,
            ServerEvent::Unwatched(_) => UNWATCHED,
            ServerEvent::ViewProgress(_) => VIEW_PROGRESS,
            ServerEvent::RequestProcessing(_) => REQUEST_PROCESSING,
            ServerEvent::MediaProgress(_) => MEDIA_PROGRESS,
            ServerEvent::MediaRating(_) => MEDIA_RATING,
            ServerEvent::EmbeddingProgress(_) => EMBEDDING_PROGRESS,
            ServerEvent::TaggingProgress(_) => TAGGING_PROGRESS,
            ServerEvent::PersonFollows(_) => PERSON_FOLLOWS,
            ServerEvent::PersonQueue(_) => PERSON_QUEUE,
            ServerEvent::Blockers(_) => BLOCKERS,
            ServerEvent::Other { name, .. } => name,
        }
    }

    /// The library the event is about, when it is about one.
    pub fn library_id(&self) -> Option<&str> {
        match self {
            ServerEvent::Library(m) => Some(&m.library.id),
            ServerEvent::LibraryStatus(m) => Some(&m.library),
            ServerEvent::Medias(m) => Some(&m.library),
            ServerEvent::UploadProgress(m) => Some(&m.library),
            ServerEvent::ConvertProgress(m) => Some(&m.library),
            ServerEvent::Episodes(m) => Some(&m.library),
            ServerEvent::Series(m) => Some(&m.library),
            ServerEvent::Movies(m) => Some(&m.library),
            ServerEvent::Books(m) => Some(&m.library),
            ServerEvent::People(m) => Some(&m.library),
            ServerEvent::Tags(m) => Some(&m.library),
            ServerEvent::Channels(m) => Some(&m.library),
            ServerEvent::RequestProcessing(m) => Some(&m.library),
            ServerEvent::MediaProgress(m) => Some(&m.library),
            ServerEvent::MediaRating(m) => Some(&m.library),
            ServerEvent::EmbeddingProgress(m) => Some(&m.library),
            ServerEvent::TaggingProgress(m) => Some(&m.library),
            ServerEvent::PersonFollows(m) => Some(&m.library),
            ServerEvent::PersonQueue(m) => Some(&m.library),
            ServerEvent::Restores(m) => m.library.as_deref(),
            ServerEvent::Other { data, .. } => data.get("library").and_then(Value::as_str),
            _ => None,
        }
    }

    /// Reads a raw event. `Ok(None)` for `heartbeat`, which only keeps the connection
    /// alive. The server wraps payloads in their variant name (`{"uploadProgress": ...}`):
    /// the wrapper is removed, as the TS client does.
    pub fn from_raw(raw: &RawEvent) -> Result<Option<Self>> {
        use names::*;
        if raw.event == HEARTBEAT {
            return Ok(None);
        }
        let data: Value = serde_json::from_str(&raw.data).map_err(|e| {
            Error::malformed(format!("event `{}` is not JSON: {e}", raw.event), None)
        })?;
        let data = unwrap_payload(&raw.event, data);
        let event = match raw.event.as_str() {
            LIBRARY => ServerEvent::Library(typed(&raw.event, data)?),
            LIBRARY_STATUS => ServerEvent::LibraryStatus(typed(&raw.event, data)?),
            MEDIAS => ServerEvent::Medias(typed(&raw.event, data)?),
            UPLOAD_PROGRESS => ServerEvent::UploadProgress(typed(&raw.event, data)?),
            CONVERT_PROGRESS => ServerEvent::ConvertProgress(typed(&raw.event, data)?),
            EPISODES => ServerEvent::Episodes(typed(&raw.event, data)?),
            SERIES => ServerEvent::Series(typed(&raw.event, data)?),
            MOVIES => ServerEvent::Movies(typed(&raw.event, data)?),
            BOOKS => ServerEvent::Books(typed(&raw.event, data)?),
            PEOPLE => ServerEvent::People(typed(&raw.event, data)?),
            TAGS => ServerEvent::Tags(typed(&raw.event, data)?),
            CHANNELS => ServerEvent::Channels(typed(&raw.event, data)?),
            BACKUPS => ServerEvent::Backups(Box::new(typed(&raw.event, data)?)),
            BACKUPS_FILES => ServerEvent::BackupsFiles(typed(&raw.event, data)?),
            RESTORES => ServerEvent::Restores(typed(&raw.event, data)?),
            WATCHED => ServerEvent::Watched(typed(&raw.event, data)?),
            UNWATCHED => ServerEvent::Unwatched(typed(&raw.event, data)?),
            VIEW_PROGRESS => ServerEvent::ViewProgress(typed(&raw.event, data)?),
            REQUEST_PROCESSING => ServerEvent::RequestProcessing(typed(&raw.event, data)?),
            MEDIA_PROGRESS => ServerEvent::MediaProgress(typed(&raw.event, data)?),
            MEDIA_RATING => ServerEvent::MediaRating(typed(&raw.event, data)?),
            EMBEDDING_PROGRESS => ServerEvent::EmbeddingProgress(typed(&raw.event, data)?),
            TAGGING_PROGRESS => ServerEvent::TaggingProgress(typed(&raw.event, data)?),
            PERSON_FOLLOWS => ServerEvent::PersonFollows(typed(&raw.event, data)?),
            PERSON_QUEUE => ServerEvent::PersonQueue(typed(&raw.event, data)?),
            BLOCKERS => ServerEvent::Blockers(typed(&raw.event, data)?),
            _ => ServerEvent::Other {
                name: raw.event.clone(),
                data,
            },
        };
        Ok(Some(event))
    }
}

/// The key the server wraps each payload in: its `SseEvent` variant, camelCase.
fn wrapper_key(event: &str) -> Option<&'static str> {
    use names::*;
    Some(match event {
        LIBRARY => "library",
        LIBRARY_STATUS => "libraryStatus",
        MEDIAS => "medias",
        UPLOAD_PROGRESS => "uploadProgress",
        CONVERT_PROGRESS => "convertProgress",
        EPISODES => "episodes",
        SERIES => "series",
        MOVIES => "movies",
        BOOKS => "books",
        PEOPLE => "people",
        TAGS => "tags",
        CHANNELS => "channels",
        BACKUPS => "backups",
        BACKUPS_FILES => "backupsFiles",
        RESTORES => "restores",
        MEDIA_PROGRESS => "mediaProgress",
        MEDIA_RATING => "mediaRating",
        WATCHED => "watched",
        UNWATCHED => "unwatched",
        VIEW_PROGRESS => "viewProgress",
        REQUEST_PROCESSING => "requestProcessing",
        EMBEDDING_PROGRESS => "embeddingProgress",
        TAGGING_PROGRESS => "taggingProgress",
        PERSON_FOLLOWS => "personFollows",
        PERSON_QUEUE => "personQueue",
        BLOCKERS => "blockers",
        _ => return None,
    })
}

fn unwrap_payload(event: &str, data: Value) -> Value {
    match (wrapper_key(event), data) {
        // Only an object: `blockers` wraps `{"blockers": [...]}`, whose own field
        // shares its name.
        (Some(key), Value::Object(mut map))
            if map.len() == 1 && map.get(key).is_some_and(Value::is_object) =>
        {
            map.remove(key).unwrap_or(Value::Null)
        }
        (_, data) => data,
    }
}

fn typed<T: DeserializeOwned>(event: &str, data: Value) -> Result<T> {
    serde_json::from_value(data)
        .map_err(|e| Error::malformed(format!("unexpected `{event}` event: {e}"), None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ElementAction;

    fn raw(event: &str, data: Value) -> RawEvent {
        RawEvent {
            event: event.to_owned(),
            data: data.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn reads_wrapped_medias_events() {
        let event = ServerEvent::from_raw(&raw(
            "medias",
            serde_json::json!({"medias": {"library": "lib1", "medias": [
                {"action": "added", "media": {"id": "m1", "name": "a.jpg", "type": "photo", "mimetype": "image/jpeg"}}
            ]}}),
        ))
        .unwrap()
        .unwrap();
        let ServerEvent::Medias(message) = &event else {
            panic!("not a medias event: {event:?}");
        };
        assert_eq!(message.medias[0].action, ElementAction::Added);
        assert_eq!(message.medias[0].media.item.id, "m1");
        assert_eq!(event.name(), "medias");
        assert_eq!(event.library_id(), Some("lib1"));
    }

    #[test]
    fn unwraps_camel_case_wrappers() {
        let event = ServerEvent::from_raw(&raw(
            "library-status",
            serde_json::json!({"libraryStatus": {"library": "lib1", "message": "delete-started"}}),
        ))
        .unwrap()
        .unwrap();
        assert!(
            matches!(event, ServerEvent::LibraryStatus(ref m) if m.message == "delete-started")
        );
    }

    #[test]
    fn reads_library_events_without_settings() {
        let event = ServerEvent::from_raw(&raw(
            "library",
            serde_json::json!({"library": {"action": "updated", "library": {
                "id": "lib1", "name": "Photos", "source": "PathProvider", "type": "photos",
                "roles": ["read"], "passwordProtected": false
            }}}),
        ))
        .unwrap()
        .unwrap();
        assert!(matches!(event, ServerEvent::Library(ref m) if m.library.name == "Photos"));
    }

    #[test]
    fn skips_heartbeats_and_keeps_unknown_events() {
        assert!(
            ServerEvent::from_raw(&raw("heartbeat", serde_json::json!({})))
                .unwrap()
                .is_none()
        );
        let event = ServerEvent::from_raw(&raw(
            "something_new",
            serde_json::json!({"library": "lib1", "progress": 3}),
        ))
        .unwrap()
        .unwrap();
        assert_eq!(event.name(), "something_new");
        assert_eq!(event.library_id(), Some("lib1"));
    }

    #[test]
    fn reads_progress_rating_embedding_and_tagging_events() {
        let event = ServerEvent::from_raw(&raw(
            "media_progress",
            serde_json::json!({"mediaProgress": {"library": "lib1", "progress": {
                "mediaRef": "m1", "userRef": "u1", "progress": 3, "modified": 10}}}),
        ))
        .unwrap()
        .unwrap();
        assert!(matches!(event, ServerEvent::MediaProgress(ref m) if m.progress.progress == 3));
        assert_eq!(event.library_id(), Some("lib1"));

        let event = ServerEvent::from_raw(&raw(
            "media_rating",
            serde_json::json!({"mediaRating": {"library": "lib1", "rating": {
                "type": "media", "refId": "m1", "userRef": "u1", "rating": 4.0, "modified": 10}}}),
        ))
        .unwrap()
        .unwrap();
        assert!(matches!(event, ServerEvent::MediaRating(ref m) if m.rating.ref_id == "m1"));

        let event = ServerEvent::from_raw(&raw(
            "embedding_progress",
            serde_json::json!({"embeddingProgress": {"library": "lib1", "state": "running",
                "embedder": "clip", "processed": 1, "embedded": 1, "total": 2}}),
        ))
        .unwrap()
        .unwrap();
        assert!(matches!(event, ServerEvent::EmbeddingProgress(ref m) if m.total == 2));
        assert_eq!(event.name(), "embedding_progress");

        let event = ServerEvent::from_raw(&raw(
            "tagging_progress",
            serde_json::json!({"taggingProgress": {"library": "lib1", "model": "tagger:wd-v3",
                "state": "completed", "processed": 3, "tagged": 2, "total": 3}}),
        ))
        .unwrap()
        .unwrap();
        assert!(matches!(event, ServerEvent::TaggingProgress(ref m)
            if m.model == "tagger:wd-v3" && m.tagged == 2
                && m.state == crate::types::tagging::TaggingPassState::Completed));
        assert_eq!(event.name(), "tagging_progress");
        assert_eq!(event.library_id(), Some("lib1"));

        let event = ServerEvent::from_raw(&raw(
            "person_follows",
            serde_json::json!({"personFollows": {"library": "lib1", "follows": [{
                "action": "updated", "added": ["m1"],
                "follow": {"id": "f1", "person": "p1", "plugin": "ig", "created": 1, "added": 1}}]}}),
        ))
        .unwrap()
        .unwrap();
        assert!(matches!(event, ServerEvent::PersonFollows(ref m) if m.follows[0].added == ["m1"]));
        assert_eq!(event.name(), "person_follows");
        assert_eq!(event.library_id(), Some("lib1"));

        let event = ServerEvent::from_raw(&raw(
            "person_queue",
            serde_json::json!({"personQueue": {"library": "lib1", "items": [{
                "action": "deleted",
                "item": {"id": "q1", "person": "p1", "follow": "f1", "plugin": "ig",
                    "key": "k", "found": 1, "content": {"type": "requests", "requests": []}}}]}}),
        ))
        .unwrap()
        .unwrap();
        assert!(matches!(event, ServerEvent::PersonQueue(ref m) if m.items[0].item.id == "q1"));
        assert_eq!(event.name(), "person_queue");
        assert_eq!(event.library_id(), Some("lib1"));

        for library in [Some("lib1"), None] {
            let event = ServerEvent::from_raw(&raw(
                "restores",
                serde_json::json!({"restores": {"library": library, "phase": "files",
                    "current": 1, "total": 2, "restored": 0, "missing": 0, "failed": 0}}),
            ))
            .unwrap()
            .unwrap();
            assert!(matches!(event, ServerEvent::Restores(ref status) if status.total == 2));
            assert_eq!(event.name(), "restores");
            assert_eq!(event.library_id(), library);
        }
    }

    #[test]
    fn reads_blockers_events() {
        let event = ServerEvent::from_raw(&raw(
            "blockers",
            serde_json::json!({"blockers": {"blockers": [
                {"action": "added", "blocker": {
                    "id": "b1",
                    "need": {"type": "verify", "domain": "a.example", "url": "https://www.a.example/check"},
                    "opened": 1765086400000_i64,
                    "waiting": [{"kind": "queueImport", "library": "lib1", "name": "A post"}]}},
                {"action": "deleted", "blocker": {
                    "id": "b2", "need": {"type": "signIn", "plugin": "p1"}, "opened": 5}}
            ]}}),
        ))
        .unwrap()
        .unwrap();
        let ServerEvent::Blockers(message) = &event else {
            panic!("not a blockers event: {event:?}");
        };
        use crate::types::blocker::{BlockedWorkKind, BlockerNeed};
        assert_eq!(message.blockers[0].action, ElementAction::Added);
        assert_eq!(
            message.blockers[0].blocker.need,
            BlockerNeed::Verify {
                domain: "a.example".into(),
                url: "https://www.a.example/check".into()
            }
        );
        assert_eq!(
            message.blockers[0].blocker.waiting[0].kind,
            BlockedWorkKind::QueueImport
        );
        assert_eq!(message.blockers[1].action, ElementAction::Deleted);
        assert!(message.blockers[1].blocker.waiting.is_empty());
        assert_eq!(event.name(), "blockers");
        assert_eq!(event.library_id(), None);

        // Not wrapped: its own field isn't taken for the wrapper.
        let bare = ServerEvent::from_raw(&raw(
            "blockers",
            serde_json::json!({"blockers": [{"action": "deleted", "blocker": {
                "id": "b2", "need": {"type": "signIn", "plugin": "p1"}, "opened": 5}}]}),
        ))
        .unwrap()
        .unwrap();
        assert!(matches!(&bare, ServerEvent::Blockers(m) if m.blockers.len() == 1));
    }

    #[test]
    fn reports_malformed_payloads() {
        let error = ServerEvent::from_raw(&RawEvent {
            event: "medias".into(),
            data: "{oops".into(),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::MalformedResponse);
    }
}
