//! The texts of an encrypted library, readable. The server keeps an encrypted
//! (`crypt`) library's names encrypted: `iv.data` strings
//! ([`redseat_crypto::decrypt_text`]) with the library's text key, derived from its
//! passphrase ([`crate::crypto::derive_text_key`]). The copy stores them as sent;
//! [`super::ServerCopy`] decrypts what it hands the apps, once the passphrase is set.
//!
//! The fields are those the web app decrypts: a media's name (older clients appended
//! `.bin`) and description; a person's, tag's or series' name and other names, and a
//! tag's path (each name in it); a movie's or book's name. Two more it leaves as they are:
//! a book's description, and the file name in a media's origin. A text that does not
//! decrypt (stored in clear) stays as it is.

use crate::crypto::Key;
use crate::mirror::{Related, RelatedEpisode};
use crate::types::ItemWithRelations;
use crate::types::Relations;
use crate::types::book::Book;
use crate::types::media::Media;
use crate::types::movie::Movie;
use crate::types::person::{Person, PersonWithRoles};
use crate::types::serie::Serie;
use crate::types::tag::Tag;

/// A value whose encrypted texts can be decrypted in place.
pub(crate) trait Reveal {
    fn reveal(&mut self, key: &Key);
}

/// `text` decrypted, or `None` when it is not an encrypted text of this key.
fn decrypt(key: &Key, text: &str) -> Option<String> {
    redseat_crypto::decrypt_text(key, text)
        .ok()
        .filter(|clear| !clear.trim().is_empty())
}

fn text(key: &Key, value: &mut String) {
    if let Some(clear) = decrypt(key, value) {
        *value = clear;
    }
}

fn texts(key: &Key, values: &mut Option<Vec<String>>) {
    for value in values.iter_mut().flatten() {
        text(key, value);
    }
}

impl Reveal for Media {
    fn reveal(&mut self, key: &Key) {
        let encrypted = self.name.strip_suffix(".bin").unwrap_or(&self.name);
        if let Some(clear) = decrypt(key, encrypted) {
            self.name = clear;
        }
        if let Some(description) = &mut self.description {
            text(key, description);
        }
        if let Some(file) = self.origin.as_mut().and_then(|link| link.file.as_mut()) {
            text(key, file);
        }
    }
}

impl Reveal for Person {
    fn reveal(&mut self, key: &Key) {
        text(key, &mut self.name);
        texts(key, &mut self.alt);
        // The web app encrypts a link's platform and id.
        for link in self.socials.iter_mut().flatten() {
            text(key, &mut link.platform);
            text(key, &mut link.id);
        }
    }
}

impl Reveal for PersonWithRoles {
    fn reveal(&mut self, key: &Key) {
        self.person.reveal(key);
    }
}

impl Reveal for Tag {
    fn reveal(&mut self, key: &Key) {
        text(key, &mut self.name);
        texts(key, &mut self.alt);
        // `/parent/child`: each name on its own.
        self.path = (self.path.split('/'))
            .map(|name| decrypt(key, name).unwrap_or_else(|| name.to_owned()))
            .collect::<Vec<_>>()
            .join("/");
    }
}

impl Reveal for Serie {
    fn reveal(&mut self, key: &Key) {
        text(key, &mut self.name);
        texts(key, &mut self.alt);
    }
}

impl Reveal for Movie {
    fn reveal(&mut self, key: &Key) {
        text(key, &mut self.name);
    }
}

impl Reveal for crate::mirror::TitleKey {
    fn reveal(&mut self, key: &Key) {
        text(key, &mut self.name);
    }
}

impl Reveal for crate::mirror::TitleRow {
    fn reveal(&mut self, key: &Key) {
        text(key, &mut self.name);
    }
}

impl Reveal for Book {
    fn reveal(&mut self, key: &Key) {
        text(key, &mut self.name);
        if let Some(overview) = &mut self.overview {
            text(key, overview);
        }
    }
}

impl Reveal for Relations {
    fn reveal(&mut self, key: &Key) {
        self.people_details.reveal(key);
        self.tags_details.reveal(key);
        self.series_details.reveal(key);
        self.movies_details.reveal(key);
        self.books_details.reveal(key);
    }
}

impl<T: Reveal> Reveal for ItemWithRelations<T> {
    fn reveal(&mut self, key: &Key) {
        self.item.reveal(key);
        self.relations.reveal(key);
    }
}

impl Reveal for RelatedEpisode {
    fn reveal(&mut self, key: &Key) {
        self.serie.reveal(key);
    }
}

impl Reveal for Related {
    fn reveal(&mut self, key: &Key) {
        self.people.reveal(key);
        self.tags.reveal(key);
        self.series.reveal(key);
        self.movies.reveal(key);
        self.books.reveal(key);
    }
}

impl<T: Reveal> Reveal for Vec<T> {
    fn reveal(&mut self, key: &Key) {
        for value in self {
            value.reveal(key);
        }
    }
}

impl<T: Reveal> Reveal for Option<T> {
    fn reveal(&mut self, key: &Key) {
        if let Some(value) = self {
            value.reveal(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use rs_plugin_common_interfaces::url::RsLink;

    use super::Reveal;
    use crate::types::media::Media;
    use crate::types::tag::Tag;

    #[test]
    fn decrypts_names_and_leaves_clear_ones() {
        let key = redseat_crypto::derive_text_key("secret");
        let encrypt = |text: &str| redseat_crypto::encrypt_text(&key, text).unwrap();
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
        media.reveal(&key);
        let origin = media.origin.as_ref().unwrap();
        assert_eq!(origin.file.as_deref(), Some("IMG_0001.HEIC"));
        assert_eq!(
            (origin.platform.as_str(), origin.id.as_str()),
            ("ios", "42")
        );
        assert_eq!(media.name, "IMG_0001.HEIC");
        assert_eq!(media.description.as_deref(), Some("At the beach"));

        let mut tag = Tag {
            id: "t".into(),
            name: encrypt("Holidays"),
            parent: Some("p".into()),
            kind: None,
            alt: Some(vec![encrypt("Vacation"), "in clear".into()]),
            thumb: None,
            params: None,
            modified: 0,
            added: 0,
            generated: false,
            path: format!("/{}/{}", encrypt("Trips"), encrypt("Holidays")),
            otherids: None,
        };
        tag.reveal(&key);
        assert_eq!(tag.name, "Holidays");
        assert_eq!(tag.alt, Some(vec!["Vacation".into(), "in clear".into()]));
        assert_eq!(tag.path, "/Trips/Holidays");

        // Another key, or a name stored in clear: left as it is.
        let mut clear = Media {
            name: "photo.jpg".into(),
            ..Default::default()
        };
        clear.reveal(&key);
        assert_eq!(clear.name, "photo.jpg");
        let mut other = Media {
            name: encrypt("secret.jpg"),
            ..Default::default()
        };
        let stored = other.name.clone();
        other.reveal(&redseat_crypto::derive_text_key("other"));
        assert_eq!(other.name, stored);
    }

    #[test]
    fn decrypts_a_person_s_names_and_links() {
        use crate::types::person::Person;
        let key = redseat_crypto::derive_text_key("secret");
        let encrypt = |text: &str| redseat_crypto::encrypt_text(&key, text).unwrap();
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
        person.reveal(&key);
        assert_eq!(person.name, "Alice");
        assert_eq!(person.alt, Some(vec!["Al".to_owned()]));
        let link = &person.socials.unwrap()[0];
        assert_eq!(
            (link.platform.as_str(), link.id.as_str()),
            ("instagram", "alice")
        );
    }
}
