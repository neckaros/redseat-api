//! The texts of an encrypted library, readable. The server keeps an encrypted (`crypt`)
//! library's names encrypted ([`LibraryKeys::read_text`]). The copy stores them as sent;
//! `app::ServerCopy` decrypts what it hands the apps, once the library is unlocked.
//!
//! The fields are those the apps encrypt: a person's, tag's or series' name and other
//! names, a person's links (platform and id), and a tag's path (each name in it); a
//! movie's or book's name, and a book's description. A media's are its name (older
//! clients appended `.bin`), its description and the file name of its origin in the first
//! version of the format, its record in the second ([`crate::record`]).
//!
//! What a text not encrypted is depends on the library:
//! - without a keyring, it was stored in clear: it stays as it is;
//! - with one, the server can't have been given any: what it sends in clear is replaced
//!   as it comes ([`Texts::clean`]). So one found in the copy was typed here, and waits to
//!   be sent: it stays as it is too.

use redseat_crypto::v2::{self, ItemType};

use crate::library_keys::LibraryKeys;
use crate::record;
use crate::types::ItemWithRelations;
use crate::types::Relations;
use crate::types::book::Book;
use crate::types::media::Media;
use crate::types::movie::Movie;
use crate::types::person::{Person, PersonWithRoles};
use crate::types::serie::Serie;
use crate::types::tag::Tag;

/// What is shown in place of a text that can't be read.
pub(crate) const UNREADABLE: &str = "Can’t be read";

/// What is done to each text of a value.
pub(crate) trait Visitor {
    /// A text of an item.
    fn text(&mut self, of: ItemType, text: &mut String);
    /// The texts of a media.
    fn media(&mut self, media: &mut Media);
}

/// A value with texts that may be encrypted.
pub(crate) trait Texts {
    fn visit(&mut self, visitor: &mut dyn Visitor);

    /// Decrypts them in place.
    fn reveal(&mut self, keys: &LibraryKeys) {
        self.visit(&mut Reader(keys));
    }

    /// Of a library with a keyring, as the server sends it: takes out what is in clear
    /// where it should be encrypted, which anyone who holds the server can write.
    /// `first_version`: something in it may still be in the first version of the format.
    #[cfg(feature = "mirror")]
    fn clean(&mut self, first_version: bool) {
        self.visit(&mut Cleaner { first_version });
    }
}

/// Decrypts in place a text of an item.
#[cfg(all(feature = "app", feature = "mirror"))]
pub(crate) fn reveal_text(keys: &LibraryKeys, of: ItemType, text: &mut String) {
    Reader(keys).text(of, text);
}

struct Reader<'a>(&'a LibraryKeys);

impl Visitor for Reader<'_> {
    fn text(&mut self, of: ItemType, text: &mut String) {
        let clear = (self.0.read_text(of, text))
            // In the first version, a wrong key may give a few blanks.
            .filter(|clear| v2::is_encrypted_text(text) || !clear.trim().is_empty());
        match clear {
            Some(clear) => *text = clear,
            None if self.0.ring().is_some() && is_encrypted(text) => *text = UNREADABLE.to_owned(),
            None => {}
        }
    }

    fn media(&mut self, media: &mut Media) {
        if media.record.is_some() {
            if !record::reveal(self.0, media) {
                media.name = UNREADABLE.to_owned();
            }
            return;
        }
        // None left that can be read.
        if self.0.v1().is_none() {
            record::hide(media);
            media.name = UNREADABLE.to_owned();
            return;
        }
        let clear = |text: &str| {
            (self.0.read_first_text(text)).filter(|clear: &String| !clear.trim().is_empty())
        };
        let encrypted = media.name.strip_suffix(".bin").unwrap_or(&media.name);
        if let Some(name) = clear(encrypted) {
            media.name = name;
        }
        let origin = media.origin.as_mut().and_then(|link| link.file.as_mut());
        for text in media.description.iter_mut().chain(origin) {
            if let Some(clear) = clear(text) {
                *text = clear;
            }
        }
    }
}

#[cfg(feature = "mirror")]
struct Cleaner {
    first_version: bool,
}

#[cfg(feature = "mirror")]
impl Visitor for Cleaner {
    fn text(&mut self, _of: ItemType, text: &mut String) {
        if !text.is_empty() && !is_encrypted(text) {
            *text = UNREADABLE.to_owned();
        }
    }

    fn media(&mut self, media: &mut Media) {
        if media.record.is_none() && !self.first_version {
            // No media is without a record any more.
            record::hide(media);
            media.name = UNREADABLE.to_owned();
            return;
        }
        record::clean(media);
    }
}

/// Whether a text is one of either version of the format, by its form.
fn is_encrypted(text: &str) -> bool {
    v2::is_encrypted_text(text) || is_first_version_text(text)
}

/// Whether a text is one of the first version, by its form: it starts with an IV of 22
/// characters, then a dot.
pub(crate) fn is_first_version_text(text: &str) -> bool {
    text.split_once('.').is_some_and(|(iv, _)| {
        iv.len() == 22
            && iv
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    })
}

impl Texts for Media {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        visitor.media(self);
    }
}

impl Texts for Person {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        visitor.text(ItemType::Person, &mut self.name);
        for alt in self.alt.iter_mut().flatten() {
            visitor.text(ItemType::Person, alt);
        }
        for link in self.socials.iter_mut().flatten() {
            visitor.text(ItemType::Person, &mut link.platform);
            visitor.text(ItemType::Person, &mut link.id);
        }
    }
}

impl Texts for PersonWithRoles {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        self.person.visit(visitor);
    }
}

impl Texts for Tag {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        visitor.text(ItemType::Tag, &mut self.name);
        for alt in self.alt.iter_mut().flatten() {
            visitor.text(ItemType::Tag, alt);
        }
        // `/parent/child`: each name on its own.
        let names = self.path.split('/').map(|name| {
            let mut name = name.to_owned();
            visitor.text(ItemType::Tag, &mut name);
            name
        });
        self.path = names.collect::<Vec<_>>().join("/");
    }
}

impl Texts for Serie {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        visitor.text(ItemType::Serie, &mut self.name);
        for alt in self.alt.iter_mut().flatten() {
            visitor.text(ItemType::Serie, alt);
        }
    }
}

impl Texts for Movie {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        visitor.text(ItemType::Movie, &mut self.name);
    }
}

impl Texts for Book {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        visitor.text(ItemType::Book, &mut self.name);
        if let Some(overview) = &mut self.overview {
            visitor.text(ItemType::Book, overview);
        }
    }
}

impl Texts for Relations {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        self.people_details.visit(visitor);
        self.tags_details.visit(visitor);
        self.series_details.visit(visitor);
        self.movies_details.visit(visitor);
        self.books_details.visit(visitor);
    }
}

impl<T: Texts> Texts for ItemWithRelations<T> {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        self.item.visit(visitor);
        self.relations.visit(visitor);
    }
}

impl<T: Texts> Texts for Vec<T> {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        for value in self {
            value.visit(visitor);
        }
    }
}

impl<T: Texts> Texts for Option<T> {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        if let Some(value) = self {
            value.visit(visitor);
        }
    }
}

#[cfg(feature = "mirror")]
impl Texts for crate::mirror::RelatedEpisode {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        self.serie.visit(visitor);
    }
}

#[cfg(feature = "mirror")]
impl Texts for crate::mirror::Related {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        self.people.visit(visitor);
        self.tags.visit(visitor);
        self.series.visit(visitor);
        self.movies.visit(visitor);
        self.books.visit(visitor);
    }
}

#[cfg(feature = "mirror")]
impl Texts for crate::mirror::Changes {
    fn visit(&mut self, visitor: &mut dyn Visitor) {
        self.tags.visit(visitor);
        self.people.visit(visitor);
        self.series.visit(visitor);
        self.movies.visit(visitor);
        self.books.visit(visitor);
        self.medias.visit(visitor);
    }
}

#[cfg(test)]
mod tests {
    use redseat_crypto::v2::{OpenKeyring, V1Keys};
    use rs_plugin_common_interfaces::url::RsLink;

    use super::*;

    /// The keys of a library without a keyring.
    fn first(passphrase: &str) -> LibraryKeys {
        LibraryKeys::of_passphrase("lib", passphrase)
    }

    /// Of one with a keyring, which has the keys of the first version or not.
    fn ring(v1: bool) -> LibraryKeys {
        let v1 = v1.then(|| V1Keys::from_password("secret"));
        LibraryKeys::of_keyring("lib", OpenKeyring::create("lib", "new words", v1).unwrap())
    }

    fn tag(name: String, alt: Vec<String>, path: String) -> Tag {
        Tag {
            id: "t".into(),
            name,
            parent: Some("p".into()),
            kind: None,
            alt: Some(alt),
            thumb: None,
            params: None,
            modified: 0,
            added: 0,
            generated: false,
            path,
            otherids: None,
        }
    }

    #[test]
    fn decrypts_names_and_leaves_clear_ones() {
        let keys = first("secret");
        let encrypt = |text: &str| keys.write_first_text(text).unwrap();
        let mut media = Media {
            name: format!("{}.bin", encrypt("IMG_0001.HEIC")),
            description: Some(encrypt("At the beach")),
            origin: Some(RsLink {
                platform: "ios".into(),
                id: "42".into(),
                file: Some(encrypt("IMG_0001.HEIC")),
                ..Default::default()
            }),
            ..Default::default()
        };
        // Read the same once the library has a keyring.
        for keys in [&keys, &ring(true)] {
            let mut media = media.clone();
            media.reveal(keys);
            let origin = media.origin.as_ref().unwrap();
            assert_eq!(origin.file.as_deref(), Some("IMG_0001.HEIC"));
            assert_eq!(
                (origin.platform.as_str(), origin.id.as_str()),
                ("ios", "42")
            );
            assert_eq!(media.name, "IMG_0001.HEIC");
            assert_eq!(media.description.as_deref(), Some("At the beach"));
        }
        // Until the keys of the first version are gone.
        media.reveal(&ring(false));
        assert_eq!(media.name, UNREADABLE);
        assert_eq!((media.description, media.origin), (None, None));

        let mut tag = tag(
            encrypt("Holidays"),
            vec![encrypt("Vacation"), "in clear".into()],
            format!("/{}/{}", encrypt("Trips"), encrypt("Holidays")),
        );
        tag.reveal(&keys);
        assert_eq!(tag.name, "Holidays");
        assert_eq!(tag.alt, Some(vec!["Vacation".into(), "in clear".into()]));
        assert_eq!(tag.path, "/Trips/Holidays");

        // Another key, or a name stored in clear: left as it is.
        let mut clear = Media {
            name: "photo.jpg".into(),
            ..Default::default()
        };
        clear.reveal(&keys);
        assert_eq!(clear.name, "photo.jpg");
        let mut other = Media {
            name: encrypt("secret.jpg"),
            ..Default::default()
        };
        let stored = other.name.clone();
        other.reveal(&first("other"));
        assert_eq!(other.name, stored);
    }

    #[test]
    fn decrypts_a_person_s_names_and_links() {
        for keys in [first("secret"), ring(false)] {
            let encrypt = |text: &str| keys.write_text(ItemType::Person, text).unwrap();
            let mut person = Person {
                name: encrypt("Alice"),
                alt: Some(vec![encrypt("Al")]),
                socials: Some(vec![RsLink {
                    platform: encrypt("instagram"),
                    id: encrypt("alice"),
                    ..Default::default()
                }]),
                ..Default::default()
            };
            person.reveal(&keys);
            assert_eq!(person.name, "Alice");
            assert_eq!(person.alt, Some(vec!["Al".to_owned()]));
            let link = &person.socials.unwrap()[0];
            assert_eq!(
                (link.platform.as_str(), link.id.as_str()),
                ("instagram", "alice")
            );
        }
    }

    #[cfg(feature = "mirror")]
    #[test]
    fn with_a_keyring_what_can_t_be_read_never_passes_for_a_name() {
        let keys = ring(false);
        let encrypt = |text: &str| keys.write_text(ItemType::Tag, text).unwrap();
        let of_a_person = keys.write_text(ItemType::Person, "Alice").unwrap();
        let of_before = first("secret").write_first_text("Before").unwrap();
        let mut sent = tag(
            encrypt("Holidays"),
            vec![of_a_person, of_before, "in clear".into(), String::new()],
            format!("/in clear/{}", encrypt("Holidays")),
        );
        sent.clean(false);
        // Typed since, and not sent yet.
        sent.alt.as_mut().unwrap().push("Typed here".into());
        sent.reveal(&keys);
        assert_eq!(sent.name, "Holidays");
        let unreadable = UNREADABLE.to_owned();
        let alt = [
            unreadable.clone(),
            unreadable.clone(),
            unreadable,
            String::new(),
            "Typed here".into(),
        ];
        assert_eq!(sent.alt.unwrap(), alt);
        assert_eq!(sent.path, format!("/{UNREADABLE}/Holidays"));
    }
}
