//! The items of the copy the queued actions change, whatever their kind ([`Item`]): read
//! once, changed in turn, put back ([`Items`]); and what the deletion of a movie, a show
//! or a book takes with it ([`Title`]).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::Inner;
use super::actions::{Action, QueuedAction, Undo};
use super::store::{Changes, Removal, SyncKind, TitleRating};
use crate::error::{Error, Result};
use crate::library::MediaItem;
use crate::library_keys::LibraryKeys;
use crate::types::book::Book;
use crate::types::channel::Channel;
use crate::types::episode::Episode;
use crate::types::media::MediaQuery;
use crate::types::movie::Movie;
use crate::types::person::Person;
use crate::types::serie::Serie;
use crate::types::tag::Tag;
use crate::types::{ItemWithRelations, Relations};

/// An item of the copy: its kind and its id in it.
pub(super) type ItemKey = (SyncKind, String);

/// The kinds of the copy's items: the list of each in [`Changes`], its map in
/// [`Items`], and its type. `of_kind!(kind, T => body)` runs `body` with `T` the type of
/// the items of `kind` (the default value for the deletions list, which has none);
/// `each_kind!(T => body)` runs it for every kind.
macro_rules! kinds {
    ($($kind:ident $list:ident $T:ty),* $(,)?) => {
        /// The items `actions` change, read from the copy once, then changed in turn.
        #[derive(Default)]
        pub(super) struct Items {
            $($list: HashMap<String, $T>,)*
            changed: HashSet<ItemKey>,
            removed: Vec<Removal>,
            /// The library's keys, when encrypted and unlocked: names compared as texts.
            keys: Option<Arc<LibraryKeys>>,
        }

        $(impl Listed for $T {
            const KIND: SyncKind = SyncKind::$kind;

            fn list(changes: &Changes) -> &Vec<Self> {
                &changes.$list
            }

            fn list_mut(changes: &mut Changes) -> &mut Vec<Self> {
                &mut changes.$list
            }

            fn map(items: &Items) -> &HashMap<String, Self> {
                &items.$list
            }

            fn map_mut(items: &mut Items) -> &mut HashMap<String, Self> {
                &mut items.$list
            }
        })*
    };
}

kinds! {
    Tags tags Tag,
    People people Person,
    Series series ItemWithRelations<Serie>,
    Movies movies ItemWithRelations<Movie>,
    Episodes episodes Episode,
    Books books ItemWithRelations<Book>,
    Medias medias MediaItem,
    Ratings ratings TitleRating,
    Channels channels Channel,
}

macro_rules! of_kind {
    ($kind:expr, $T:ident => $body:expr) => {
        match $kind {
            $crate::mirror::SyncKind::Tags => {
                type $T = $crate::types::tag::Tag;
                $body
            }
            $crate::mirror::SyncKind::People => {
                type $T = $crate::types::person::Person;
                $body
            }
            $crate::mirror::SyncKind::Series => {
                type $T = $crate::types::ItemWithRelations<$crate::types::serie::Serie>;
                $body
            }
            $crate::mirror::SyncKind::Movies => {
                type $T = $crate::types::ItemWithRelations<$crate::types::movie::Movie>;
                $body
            }
            $crate::mirror::SyncKind::Episodes => {
                type $T = $crate::types::episode::Episode;
                $body
            }
            $crate::mirror::SyncKind::Books => {
                type $T = $crate::types::ItemWithRelations<$crate::types::book::Book>;
                $body
            }
            $crate::mirror::SyncKind::Medias => {
                type $T = $crate::library::MediaItem;
                $body
            }
            $crate::mirror::SyncKind::Ratings => {
                type $T = $crate::mirror::TitleRating;
                $body
            }
            $crate::mirror::SyncKind::Channels => {
                type $T = $crate::types::channel::Channel;
                $body
            }
            $crate::mirror::SyncKind::Deleted => Default::default(),
        }
    };
}
pub(super) use of_kind;

/// Where the items of a kind are.
pub(super) trait Listed: Clone + DeserializeOwned {
    const KIND: SyncKind;
    fn list(changes: &Changes) -> &Vec<Self>;
    fn list_mut(changes: &mut Changes) -> &mut Vec<Self>;
    fn map(items: &Items) -> &HashMap<String, Self>;
    fn map_mut(items: &mut Items) -> &mut HashMap<String, Self>;
}

/// An item of the copy: how actions change it, and what the server sends without it.
pub(super) trait Item: Listed {
    /// Its id in the copy.
    fn key(&self) -> String;
    fn modified(&self) -> i64;
    /// Changes it as an action of `at` (Unix ms) does; returns how to undo it.
    fn apply(&mut self, action: &Action, at: i64, keys: Option<&LibraryKeys>) -> Option<Undo>;
    /// Puts back what an action changed.
    fn undo(&mut self, undo: Undo);

    /// Its relations, for a kind the server may send without them.
    fn relations(&mut self) -> Option<&mut Option<Relations>> {
        None
    }

    /// Takes `stored`'s values the server keeps per user (watched, progress, a media's
    /// rating).
    fn keep_viewing(&mut self, _stored: &Self) {}

    /// What the deletion of `title` does to it; `None` when it is not linked to it.
    fn fate(&self, _title: &Title<'_>) -> Option<Fate> {
        None
    }

    /// Takes it out of `title`, deleted.
    fn unlink(&mut self, _title: &Title<'_>) {}

    /// Gives it back the links `before` has.
    fn relink(&mut self, _before: &Self) {}
}

/// A movie, a show or a book an action deletes.
pub(super) struct Title<'a> {
    pub(super) kind: SyncKind,
    pub(super) id: &'a str,
    /// Whether its medias are deleted with it.
    pub(super) medias: bool,
}

/// What the deletion of a title does to an item, as the server does it.
pub(super) enum Fate {
    /// Deleted: the title, a show's episodes, the title's medias if asked.
    Gone,
    /// Kept, out of the title: its medias otherwise, a show's movies and books.
    Unlinked,
}

impl Title<'_> {
    pub(super) fn is(&self, kind: SyncKind, id: &str) -> bool {
        self.kind == kind && self.id == id
    }

    fn holds(&self, ids: Option<&Vec<String>>) -> bool {
        ids.into_iter().flatten().any(|id| id == self.id)
    }

    /// Whether an item with these relations is in this show.
    fn has_in_series(&self, relations: Option<&Relations>) -> bool {
        self.kind == SyncKind::Series
            && (relations.and_then(|r| r.series.as_ref()).into_iter())
                .flatten()
                .any(|serie| serie.id == self.id)
    }

    fn leave_series(&self, relations: &mut Relations) {
        if let Some(series) = relations.series.as_mut() {
            series.retain(|serie| serie.id != self.id);
        }
        if let Some(details) = relations.series_details.as_mut() {
            details.retain(|serie| serie.id != self.id);
        }
    }
}

/// What the deletion of a title puts back when discarded: the items it deleted
/// (`gone`), and those it unlinked as they were (only their links are put back).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct TitleUndo {
    pub(super) gone: Changes,
    pub(super) unlinked: Changes,
}

impl TitleUndo {
    /// Every item it holds.
    pub(super) fn keys(&self) -> HashSet<ItemKey> {
        let mut keys = self.gone.keys();
        keys.extend(self.unlinked.keys());
        keys
    }

    /// Holds the items the server sent since that the deletion took, unless older than
    /// those held; returns those it holds now.
    pub(super) fn hold(&mut self, taken: Changes) -> HashSet<ItemKey> {
        let held = self.gone.versions();
        let mut keys = HashSet::new();
        for ((key, item), modified) in (taken.split().into_iter()).map(|(key, item)| {
            let modified = item.versions().into_values().next().unwrap_or(0);
            ((key, item), modified)
        }) {
            if held.get(&key).is_none_or(|kept| modified >= *kept) {
                self.forget(&key);
                self.gone.extend(item);
                keys.insert(key);
            }
        }
        keys
    }

    /// Holds an item no more.
    pub(super) fn forget(&mut self, key: &ItemKey) {
        for held in [&mut self.gone, &mut self.unlinked] {
            of_kind!(key.0, T => T::list_mut(held).retain(|item| item.key() != key.1));
        }
    }

    /// What a later version `newer` says of the item `key`: gone, unlinked, or nothing.
    pub(super) fn replace(&mut self, key: &ItemKey, newer: TitleUndo) {
        self.forget(key);
        self.gone.extend(newer.gone);
        self.unlinked.extend(newer.unlinked);
    }
}

impl Changes {
    /// The items to write, each with its `modified`.
    pub(super) fn versions(&self) -> HashMap<ItemKey, i64> {
        let mut versions = HashMap::new();
        for kind in SyncKind::ALL {
            of_kind!(kind, T => versions.extend(
                T::list(self).iter().map(|item| ((kind, item.key()), item.modified()))
            ));
        }
        versions
    }

    /// The items to write.
    pub(super) fn keys(&self) -> HashSet<ItemKey> {
        self.versions().into_keys().collect()
    }

    /// Each item to write, alone.
    pub(super) fn split(mut self) -> Vec<(ItemKey, Changes)> {
        let mut split = Vec::new();
        for kind in SyncKind::ALL {
            of_kind!(kind, T => for item in std::mem::take(T::list_mut(&mut self)) {
                let key = (kind, item.key());
                let mut alone = Changes::default();
                T::list_mut(&mut alone).push(item);
                split.push((key, alone));
            });
        }
        split
    }

    /// Adds the items to write of `other`.
    pub(super) fn extend(&mut self, mut other: Changes) {
        for kind in SyncKind::ALL {
            of_kind!(kind, T => {
                let more = std::mem::take(T::list_mut(&mut other));
                T::list_mut(self).extend(more);
            });
        }
    }
}

/// Takes `title` out of what the server sent: what its deletion deletes (`gone`), and
/// what it unlinks, as it was.
pub(super) fn take(changes: &mut Changes, title: &Title<'_>) -> TitleUndo {
    let mut undo = TitleUndo::default();
    for kind in SyncKind::ALL {
        of_kind!(kind, T => for mut item in std::mem::take(T::list_mut(changes)) {
            match item.fate(title) {
                Some(Fate::Gone) => {
                    T::list_mut(&mut undo.gone).push(item);
                    continue;
                }
                Some(Fate::Unlinked) => {
                    T::list_mut(&mut undo.unlinked).push(item.clone());
                    item.unlink(title);
                }
                None => {}
            }
            T::list_mut(changes).push(item);
        });
    }
    undo
}

/// Gives tag `root` the path its parent gives it, and its descendants theirs, as the
/// server does; returns the tags whose path changed. A tag whose parent is not in the
/// copy keeps its own.
pub(super) fn repath(tags: &mut HashMap<String, Tag>, root: &str) -> Vec<String> {
    let Some(tag) = tags.get(root) else {
        return Vec::new();
    };
    let path = match tag.parent.as_deref().filter(|parent| !parent.is_empty()) {
        None => "/".to_owned(),
        Some(parent) => (tags.get(parent)).map_or_else(|| tag.path.clone(), Tag::childs_path),
    };
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    for tag in tags.values() {
        if let Some(parent) = &tag.parent {
            (children.entry(parent.clone()).or_default()).push(tag.id.clone());
        }
    }
    let mut changed = Vec::new();
    let mut seen = HashSet::new();
    let mut next = vec![(root.to_owned(), path)];
    while let Some((id, path)) = next.pop() {
        let Some(tag) = tags.get_mut(&id) else {
            continue;
        };
        // Two moves that put each under the other: the server refuses the second.
        if !seen.insert(id.clone()) {
            continue;
        }
        let below = Tag {
            path: path.clone(),
            ..tag.clone()
        }
        .childs_path();
        if tag.path != path {
            tag.path = path;
            changed.push(id.clone());
        }
        next.extend((children.get(&id).into_iter().flatten()).map(|c| (c.clone(), below.clone())));
    }
    changed
}

/// The items an action changes: its target, and what a title's deletion holds. Tags put
/// under others change the tree, which has a key of its own: such changes go in order.
pub(super) fn touched(queued: &QueuedAction) -> HashSet<ItemKey> {
    let mut keys = HashSet::from([queued.action.target()]);
    if queued.action.moves_tag() {
        keys.insert((SyncKind::Tags, String::new()));
    }
    if queued.action.deleted_title().is_some()
        && let Some(undo) = Undo::title(queued.undo.as_ref())
    {
        keys.extend(undo.keys());
    }
    keys
}

/// The ids of those of `actions` (one library's) whose changes and those of the items
/// `keys` depend on each other: they change one of them, or an item another of them
/// changes; or one deletes a title and the other changes links (or deletes a media),
/// whatever the item: what the deletion takes depends on them.
pub(super) fn connected(
    actions: &[QueuedAction],
    mut keys: HashSet<ItemKey>,
    more: &[Action],
) -> HashSet<i64> {
    let links =
        |action: &Action| action.changes_links() || matches!(action, Action::MediaDelete { .. });
    let mut titles = more.iter().any(|a| a.deleted_title().is_some());
    let mut linked = more.iter().any(links);
    let mut left: Vec<_> = actions.iter().map(|a| (a, touched(a))).collect();
    let mut found = HashSet::new();
    loop {
        let before = found.len();
        left.retain(|(queued, touched)| {
            let title = queued.action.deleted_title().is_some();
            let link = links(&queued.action);
            if touched.is_disjoint(&keys) && !(title && linked) && !(link && titles) {
                return true;
            }
            found.insert(queued.id);
            keys.extend(touched.iter().cloned());
            titles |= title;
            linked |= link;
            false
        });
        if found.len() == before {
            return found;
        }
    }
}

impl Items {
    /// Reads what `new` actions change, what depends on it in the queue (`queued`, one
    /// library's: see [`connected`]) and what `dropped` ones changed.
    pub(super) async fn read(
        inner: &Inner,
        library: &str,
        new: &[Action],
        queued: &[QueuedAction],
        dropped: &HashSet<i64>,
    ) -> Result<Self> {
        let mut items = Items {
            keys: inner.keys_of(library),
            ..Default::default()
        };
        for title in new.iter().filter_map(Action::deleted_title) {
            items.read_linked(inner, library, &title).await?;
        }
        let mut keys: HashSet<ItemKey> = new.iter().map(Action::target).collect();
        for kind in SyncKind::ALL {
            of_kind!(kind, T => keys.extend(
                T::map(&items).keys().map(|id| (kind, id.clone()))
            ));
        }
        // A title's rating and its other actions go with it (see `drops`).
        let titles: Vec<&Action> = (new.iter())
            .filter(|a| a.deleted_title().is_some())
            .collect();
        for action in queued.iter().filter(|a| {
            dropped.contains(&a.id) || titles.iter().any(|title| title.replaces(&a.action))
        }) {
            keys.extend(touched(action));
        }
        let found = connected(queued, keys.clone(), new);
        let found: Vec<&QueuedAction> = queued.iter().filter(|a| found.contains(&a.id)).collect();
        keys.extend(found.iter().flat_map(|a| touched(a)));
        let updates_tag = |action: &Action| matches!(action, Action::TagUpdate { .. });
        if new.iter().any(updates_tag) || found.iter().any(|a| updates_tag(&a.action)) {
            // The whole tree: the paths follow it.
            keys.retain(|(kind, _)| *kind != SyncKind::Tags);
            items.tags = inner.stored_tags(library).await?;
        }
        let mut ids: HashMap<SyncKind, Vec<String>> = HashMap::new();
        for (kind, id) in keys {
            ids.entry(kind).or_default().push(id);
        }
        for (kind, ids) in ids {
            of_kind!(kind, T => {
                let found = inner.stored::<T>(library, kind, ids).await?;
                T::map_mut(&mut items).extend(found.into_iter().map(|item| (item.key(), item)));
            });
        }
        Ok(items)
    }

    /// Reads the items the deletion of `title` changes.
    async fn read_linked(&mut self, inner: &Inner, library: &str, title: &Title<'_>) -> Result<()> {
        let id = || Some(title.id.to_owned());
        let mut query = MediaQuery::default();
        match title.kind {
            SyncKind::Movies => query.movie = id(),
            SyncKind::Books => query.book = id(),
            SyncKind::Series => {
                query.series = vec![title.id.to_owned()];
                for kind in [SyncKind::Episodes, SyncKind::Movies, SyncKind::Books] {
                    let serie = (kind == SyncKind::Episodes).then(id).flatten();
                    let values = inner.store.items(library, kind, serie).await?;
                    of_kind!(kind, T => for item in inner.parsed::<T>(kind, values)? {
                        if item.fate(title).is_some() {
                            T::map_mut(self).insert(item.key(), item);
                        }
                    });
                }
            }
            _ => return Ok(()),
        }
        let medias = inner.store.medias(library, query, 0).await?;
        (self.medias).extend(medias.into_iter().map(|media| (media.key(), media)));
        Ok(())
    }

    /// Whether queuing `action` drops `older`, not sent yet: see [`Action::replaces`];
    /// and anything on a media the deletion of a title deletes with it, but what links
    /// it to the title (the server deletes the medias it knows as the title's).
    pub(super) fn drops(&self, action: &Action, older: &Action) -> bool {
        action.replaces(older)
            || action.deleted_title().is_some_and(|title| {
                let (kind, id) = older.target();
                kind == SyncKind::Medias
                    && !older.changes_links()
                    && (self.medias.get(&id))
                        .is_some_and(|media| matches!(media.fate(&title), Some(Fate::Gone)))
            })
    }

    /// Refuses an action the server would: a tag put under a tag that is not there, or
    /// under one of its own descendants.
    pub(super) fn check(&self, action: &Action) -> Result<()> {
        let Action::TagUpdate { tag, data } = action else {
            return Ok(());
        };
        let mut parent = data.parent.as_deref().filter(|parent| !parent.is_empty());
        if parent.is_some_and(|parent| !self.tags.contains_key(parent)) {
            return Err(Error::transport("The parent tag is not in the library."));
        }
        let mut seen = HashSet::new();
        while let Some(id) = parent {
            if id == tag {
                return Err(Error::transport(
                    "Choose a parent outside this tag's descendants.",
                ));
            }
            if !seen.insert(id) {
                break;
            }
            parent = self.tags.get(id).and_then(|tag| tag.parent.as_deref());
        }
        Ok(())
    }

    /// Undoes the actions `dropped` of the queue: those that depend on them are undone
    /// too, the newest first, and those kept made again in order, their own undo now
    /// right. Returns the ids of the actions made again.
    pub(super) fn redo(
        &mut self,
        queued: &mut [QueuedAction],
        dropped: &HashSet<i64>,
    ) -> HashSet<i64> {
        let mut keys = HashSet::new();
        for action in queued.iter().filter(|a| dropped.contains(&a.id)) {
            keys.extend(touched(action));
        }
        let mut found = connected(queued, keys, &[]);
        let actions = |queued: &&mut QueuedAction| found.contains(&queued.id);
        for queued in queued.iter_mut().filter(actions).rev() {
            if let Some(undo) = queued.undo.as_ref().and_then(Undo::from_json) {
                self.undo(&queued.action, undo);
            }
        }
        found.retain(|id| !dropped.contains(id));
        for queued in queued.iter_mut().filter(|a| found.contains(&a.id)) {
            queued.undo = (self.apply(&queued.action, queued.created)).and_then(|u| u.to_json());
        }
        found
    }

    /// Makes an action's change; returns how to undo it (`None`: the copy does not
    /// have its item, or the server will refuse it now, see [`Self::check`]: a tag put
    /// under another whose own move was discarded).
    pub(super) fn apply(&mut self, action: &Action, at: i64) -> Option<Undo> {
        if self.check(action).is_err() {
            return None;
        }
        if let Some(title) = action.deleted_title() {
            return Some(Undo::Title(Box::new(self.delete_title(&title))));
        }
        let (kind, id) = action.target();
        match kind {
            SyncKind::Medias if matches!(action, Action::MediaDelete { .. }) => {
                let media = self.remove::<MediaItem>(&id)?;
                return Some(Undo::Media {
                    media: Box::new(media),
                });
            }
            // A title the copy has no rating of gets one: undone, it goes.
            SyncKind::Ratings if !self.ratings.contains_key(&id) => {
                self.insert(action.new_rating()?);
                return Some(Undo::Rating(None));
            }
            _ => {}
        }
        let keys = self.keys.clone();
        let undo = of_kind!(kind, T => {
            T::map_mut(self).get_mut(&id)?.apply(action, at, keys.as_deref())
        });
        self.changed.insert((kind, id.clone()));
        if kind == SyncKind::Tags {
            self.repath(&id);
        }
        undo
    }

    /// Puts back what an action changed.
    fn undo(&mut self, action: &Action, undo: Undo) {
        let (kind, id) = action.target();
        match undo {
            Undo::Media { media } => return self.insert(*media),
            Undo::Title(undo) => return self.undelete_title(*undo),
            // There was no rating of the title: it goes.
            Undo::Rating(None) if kind == SyncKind::Ratings => {
                self.remove::<TitleRating>(&id);
                return;
            }
            undo => {
                let found = of_kind!(kind, T => T::map_mut(self).get_mut(&id).map(|item| {
                    item.undo(undo)
                }));
                if found.is_none() {
                    return;
                }
            }
        }
        self.changed.insert((kind, id.clone()));
        if kind == SyncKind::Tags {
            self.repath(&id);
        }
    }

    fn repath(&mut self, tag: &str) {
        let changed = repath(&mut self.tags, tag);
        (self.changed).extend(changed.into_iter().map(|id| (SyncKind::Tags, id)));
    }

    fn insert<T: Item>(&mut self, item: T) {
        let key = (T::KIND, item.key());
        self.removed.retain(|r| !(r.kind == key.0 && r.id == key.1));
        T::map_mut(self).insert(key.1.clone(), item);
        self.changed.insert(key);
    }

    fn remove<T: Item>(&mut self, id: &str) -> Option<T> {
        let item = T::map_mut(self).remove(id)?;
        self.changed.remove(&(T::KIND, id.to_owned()));
        self.removed.push(Removal {
            kind: T::KIND,
            id: id.to_owned(),
            date: None,
        });
        Some(item)
    }

    fn delete_title(&mut self, title: &Title<'_>) -> TitleUndo {
        let mut linked = Changes::default();
        for kind in SyncKind::ALL {
            of_kind!(kind, T => T::list_mut(&mut linked).extend(
                T::map(self).values().filter(|item| item.fate(title).is_some()).cloned()
            ));
        }
        let undo = take(&mut linked, title);
        for (kind, id) in undo.gone.keys() {
            of_kind!(kind, T => {
                self.remove::<T>(&id);
            });
        }
        self.insert_all(linked);
        undo
    }

    /// Puts back what the deletion of a title took. An item it unlinked that is not in
    /// the copy any more stays out of it.
    fn undelete_title(&mut self, undo: TitleUndo) {
        for (key, item) in undo.gone.split() {
            if !of_kind!(key.0, T => T::map(self).contains_key(&key.1)) {
                self.insert_all(item);
            }
        }
        for kind in SyncKind::ALL {
            of_kind!(kind, T => for before in T::list(&undo.unlinked) {
                let id = before.key();
                if let Some(item) = T::map_mut(self).get_mut(&id) {
                    item.relink(before);
                    self.changed.insert((kind, id));
                }
            });
        }
    }

    fn insert_all(&mut self, mut changes: Changes) {
        for kind in SyncKind::ALL {
            of_kind!(kind, T => for item in std::mem::take(T::list_mut(&mut changes)) {
                self.insert(item);
            });
        }
    }

    /// What was changed, to write to the copy.
    pub(super) fn into_changes(mut self) -> Changes {
        let mut changes = Changes::default();
        for kind in SyncKind::ALL {
            of_kind!(kind, T => {
                let items = std::mem::take(T::map_mut(&mut self));
                T::list_mut(&mut changes).extend(
                    (items.into_iter())
                        .filter(|(id, _)| self.changed.contains(&(kind, id.clone())))
                        .map(|(_, item)| item),
                );
            });
        }
        changes.removed = self.removed;
        changes
    }
}

impl Inner {
    /// Every tag of `library` in the copy, by id.
    pub(super) async fn stored_tags(&self, library: &str) -> Result<HashMap<String, Tag>> {
        let tags = self.store.items(library, SyncKind::Tags, None).await?;
        let tags = self.parsed::<Tag>(SyncKind::Tags, tags)?;
        Ok(tags.into_iter().map(|tag| (tag.id.clone(), tag)).collect())
    }

    /// The items of the copy with these ids, by id.
    pub(super) async fn stored_map<T: Item>(
        &self,
        library: &str,
        ids: Vec<String>,
    ) -> Result<HashMap<String, T>> {
        let items = self.stored::<T>(library, T::KIND, ids).await?;
        Ok(items.into_iter().map(|item| (item.key(), item)).collect())
    }
}

impl Item for MediaItem {
    fn key(&self) -> String {
        self.item.id.clone()
    }

    fn modified(&self) -> i64 {
        self.item.modified.unwrap_or(0)
    }

    fn apply(&mut self, action: &Action, _at: i64, _keys: Option<&LibraryKeys>) -> Option<Undo> {
        action.apply_media(self)
    }

    fn undo(&mut self, undo: Undo) {
        match undo {
            Undo::Title(undo) => relink(self, &undo),
            undo => undo.undo_media(self),
        }
    }

    fn relations(&mut self) -> Option<&mut Option<Relations>> {
        Some(&mut self.relations)
    }

    fn keep_viewing(&mut self, stored: &Self) {
        self.item.progress = stored.item.progress;
        self.item.rating = stored.item.rating;
    }

    fn fate(&self, title: &Title<'_>) -> Option<Fate> {
        let relations = self.relations.as_ref();
        let linked = match title.kind {
            SyncKind::Movies => title.holds(relations.and_then(|r| r.movies.as_ref())),
            SyncKind::Books => title.holds(relations.and_then(|r| r.books.as_ref())),
            _ => title.has_in_series(relations),
        };
        linked.then_some(match title.medias {
            true => Fate::Gone,
            false => Fate::Unlinked,
        })
    }

    fn unlink(&mut self, title: &Title<'_>) {
        let Some(relations) = self.relations.as_mut() else {
            return;
        };
        match title.kind {
            // A media has one movie and one book at most.
            SyncKind::Movies => (relations.movies, relations.movies_details) = (None, None),
            SyncKind::Books => (relations.books, relations.books_details) = (None, None),
            _ => title.leave_series(relations),
        }
    }

    fn relink(&mut self, before: &Self) {
        let before = before.relations.clone().unwrap_or_default();
        let relations = self.relations.get_or_insert_with(Default::default);
        relations.movies = before.movies;
        relations.movies_details = before.movies_details;
        relations.books = before.books;
        relations.books_details = before.books_details;
        relations.series = before.series;
        relations.series_details = before.series_details;
    }
}

impl Item for ItemWithRelations<Movie> {
    fn key(&self) -> String {
        self.item.id.clone()
    }

    fn modified(&self) -> i64 {
        date(self.item.modified)
    }

    fn apply(&mut self, action: &Action, at: i64, _keys: Option<&LibraryKeys>) -> Option<Undo> {
        action.apply_movie(self, at)
    }

    fn undo(&mut self, undo: Undo) {
        match undo {
            Undo::Title(undo) => relink(self, &undo),
            undo => undo.undo_movie(self),
        }
    }

    fn relations(&mut self) -> Option<&mut Option<Relations>> {
        Some(&mut self.relations)
    }

    fn keep_viewing(&mut self, stored: &Self) {
        self.item.watched = stored.item.watched;
        self.item.progress = stored.item.progress;
        self.item.progress_modified = stored.item.progress_modified;
    }

    fn fate(&self, title: &Title<'_>) -> Option<Fate> {
        if title.is(SyncKind::Movies, &self.item.id) {
            return Some(Fate::Gone);
        }
        (title.has_in_series(self.relations.as_ref())).then_some(Fate::Unlinked)
    }

    fn unlink(&mut self, title: &Title<'_>) {
        if let Some(relations) = self.relations.as_mut() {
            title.leave_series(relations);
        }
    }

    fn relink(&mut self, before: &Self) {
        let before = before.relations.clone().unwrap_or_default();
        let relations = self.relations.get_or_insert_with(Default::default);
        relations.series = before.series;
        relations.series_details = before.series_details;
    }
}

impl Item for ItemWithRelations<Serie> {
    fn key(&self) -> String {
        self.item.id.clone()
    }

    fn modified(&self) -> i64 {
        date(self.item.modified)
    }

    fn apply(&mut self, action: &Action, _at: i64, _keys: Option<&LibraryKeys>) -> Option<Undo> {
        action.apply_serie(self)
    }

    fn undo(&mut self, undo: Undo) {
        undo.undo_serie(self);
    }

    fn relations(&mut self) -> Option<&mut Option<Relations>> {
        Some(&mut self.relations)
    }

    fn fate(&self, title: &Title<'_>) -> Option<Fate> {
        (title.is(SyncKind::Series, &self.item.id)).then_some(Fate::Gone)
    }
}

impl Item for ItemWithRelations<Book> {
    fn key(&self) -> String {
        self.item.id.clone()
    }

    fn modified(&self) -> i64 {
        date(self.item.modified)
    }

    fn apply(&mut self, action: &Action, _at: i64, _keys: Option<&LibraryKeys>) -> Option<Undo> {
        action.apply_book(self)
    }

    fn undo(&mut self, undo: Undo) {
        match undo {
            Undo::Title(undo) => relink(self, &undo),
            undo => undo.undo_book(self),
        }
    }

    fn relations(&mut self) -> Option<&mut Option<Relations>> {
        Some(&mut self.relations)
    }

    fn keep_viewing(&mut self, stored: &Self) {
        self.item.watched = stored.item.watched;
    }

    fn fate(&self, title: &Title<'_>) -> Option<Fate> {
        if title.is(SyncKind::Books, &self.item.id) {
            return Some(Fate::Gone);
        }
        (self.item.serie_ref.as_deref())
            .is_some_and(|serie| title.is(SyncKind::Series, serie))
            .then_some(Fate::Unlinked)
    }

    /// The server keeps its volume.
    fn unlink(&mut self, _title: &Title<'_>) {
        self.item.serie_ref = None;
        self.item.chapter = None;
    }

    fn relink(&mut self, before: &Self) {
        self.item.serie_ref = before.item.serie_ref.clone();
        self.item.chapter = before.item.chapter;
    }
}

impl Item for Episode {
    fn key(&self) -> String {
        self.id()
    }

    fn modified(&self) -> i64 {
        date(self.modified)
    }

    fn apply(&mut self, action: &Action, at: i64, _keys: Option<&LibraryKeys>) -> Option<Undo> {
        action.apply_episode(self, at)
    }

    fn undo(&mut self, undo: Undo) {
        undo.undo_episode(self);
    }

    fn keep_viewing(&mut self, stored: &Self) {
        self.watched = stored.watched;
        self.progress = stored.progress;
        self.progress_modified = stored.progress_modified;
    }

    fn fate(&self, title: &Title<'_>) -> Option<Fate> {
        (title.is(SyncKind::Series, &self.serie)).then_some(Fate::Gone)
    }
}

impl Item for Tag {
    fn key(&self) -> String {
        self.id.clone()
    }

    fn modified(&self) -> i64 {
        date(self.modified)
    }

    fn apply(&mut self, action: &Action, _at: i64, keys: Option<&LibraryKeys>) -> Option<Undo> {
        action.apply_tag(self, keys)
    }

    fn undo(&mut self, undo: Undo) {
        undo.undo_tag(self);
    }
}

impl Item for Person {
    fn key(&self) -> String {
        self.id.clone()
    }

    fn modified(&self) -> i64 {
        date(self.modified)
    }

    fn apply(&mut self, action: &Action, _at: i64, keys: Option<&LibraryKeys>) -> Option<Undo> {
        action.apply_person(self, keys)
    }

    fn undo(&mut self, undo: Undo) {
        undo.undo_person(self);
    }
}

impl Item for TitleRating {
    fn key(&self) -> String {
        self.id.clone()
    }

    fn modified(&self) -> i64 {
        self.modified
    }

    fn apply(&mut self, action: &Action, _at: i64, _keys: Option<&LibraryKeys>) -> Option<Undo> {
        action.apply_rating(self)
    }

    fn undo(&mut self, undo: Undo) {
        if let Undo::Rating(Some(before)) = undo {
            self.rating = f64::from(before);
        }
    }
}

impl Item for Channel {
    fn key(&self) -> String {
        self.id.clone()
    }

    fn modified(&self) -> i64 {
        self.modified.unwrap_or(0)
    }

    fn apply(&mut self, action: &Action, _at: i64, _keys: Option<&LibraryKeys>) -> Option<Undo> {
        action.apply_channel(self)
    }

    fn undo(&mut self, undo: Undo) {
        undo.undo_channel(self);
    }
}

/// Gives back to `item` the links the deletion of a title took from it.
fn relink<T: Item>(item: &mut T, undo: &TitleUndo) {
    let key = item.key();
    if let Some(before) = (T::list(&undo.unlinked).iter()).find(|before| before.key() == key) {
        item.relink(before);
    }
}

fn date(modified: u64) -> i64 {
    i64::try_from(modified).unwrap_or(i64::MAX)
}
