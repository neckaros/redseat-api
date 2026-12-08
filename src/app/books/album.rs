//! Reading an album: a book's file that is a ZIP (or RAR) of images, a comic or a
//! manga, read page by page in the app as the gallery app reads it.
//!
//! [`AlbumReader`] is where the user is and what a page turn does: one page at a time,
//! or two side by side in a wide window (pages paired in file order, 1–2, 3–4..., an
//! odd last page alone). A turn says the page to save as the file's progress (the
//! last page shown) and whether the book is now read: reaching the last page from an
//! earlier one marks it read, reopening on it or going back from it does not.
//!
//! The server gives a page's image ([`ServerCopy::album_page`]); the page reached goes
//! to the copy's action queue ([`ServerCopy::set_album_page`]), offline too.

use crate::error::Result;
use crate::mirror::Action;
use crate::types::media::{FileType, Media, MediaFileQuery};

use super::{ReadingDirection, ServerCopy};

/// Pages read ahead of the one shown, and kept behind it, one at a time.
const AHEAD: usize = 3;

/// Whether a media is an album: read page by page in the app.
pub fn is_album(media: &Media) -> bool {
    media.kind == FileType::Album && media.pages.is_some_and(|pages| pages > 0)
}

/// What a page turn did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Turn {
    /// The page to save as the file's progress (1-based); `None` when it did not move.
    pub progress: Option<usize>,
    /// The last page was reached from an earlier one: the book is read.
    pub finished: bool,
}

/// Where the user is in an album, and what turning its pages does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumReader {
    pages: usize,
    /// The page the user is on (1-based): the last one shown.
    page: usize,
    /// Two pages side by side.
    spread: bool,
    /// The book was read before or since it opened.
    read: bool,
    direction: ReadingDirection,
}

impl AlbumReader {
    /// An album of `media`, opened where the user left it (its progress, a page),
    /// else on its first page. `read`: the book is read already.
    pub fn new(media: &Media, read: bool) -> AlbumReader {
        let pages = media.pages.unwrap_or(0);
        let page = media.progress.unwrap_or(1).clamp(1, pages.max(1));
        AlbumReader {
            pages,
            page,
            spread: false,
            read,
            direction: ReadingDirection::LeftToRight,
        }
    }

    /// Which way its pages turn ([`super::reading_direction`], `BookPage::direction`).
    pub fn direction(&self) -> ReadingDirection {
        self.direction
    }

    pub fn set_direction(&mut self, direction: ReadingDirection) {
        self.direction = direction;
    }

    /// The pages shown, from left to right on the screen: a manga's spread has its
    /// next page on the left.
    pub fn laid_out(&self) -> Vec<usize> {
        let (first, last) = self.shown();
        let mut pages: Vec<usize> = (first..=last).filter(|page| *page > 0).collect();
        if self.direction == ReadingDirection::RightToLeft {
            pages.reverse();
        }
        pages
    }

    pub fn pages(&self) -> usize {
        self.pages
    }

    /// The page the user is on (1-based).
    pub fn page(&self) -> usize {
        self.page
    }

    pub fn is_spread(&self) -> bool {
        self.spread
    }

    /// Shows two pages side by side, or one.
    pub fn set_spread(&mut self, spread: bool) {
        self.spread = spread;
    }

    /// The book is read (marked elsewhere, or not anymore).
    pub fn set_read(&mut self, read: bool) {
        self.read = read;
    }

    /// The pages shown, first and last (the same one alone).
    pub fn shown(&self) -> (usize, usize) {
        if self.pages == 0 {
            return (0, 0);
        }
        if !self.spread {
            return (self.page, self.page);
        }
        let first = (self.page - 1) / 2 * 2 + 1;
        (first, (first + 1).min(self.pages))
    }

    /// "12 / 48", or "11–12 / 48" for two pages.
    pub fn label(&self) -> String {
        match self.shown() {
            (first, last) if first != last => format!("{first}–{last} / {}", self.pages),
            (page, _) => format!("{page} / {}", self.pages),
        }
    }

    pub fn has_previous(&self) -> bool {
        self.shown().0 > 1
    }

    pub fn has_next(&self) -> bool {
        self.shown().1 < self.pages
    }

    /// The next page, or the next two.
    pub fn next_page(&mut self) -> Turn {
        let (_, last) = self.shown();
        self.go_to(last + 1)
    }

    /// The previous page, or the previous two.
    pub fn previous_page(&mut self) -> Turn {
        let (first, _) = self.shown();
        if first <= 1 {
            return Turn::default();
        }
        let target = if self.spread { first - 2 } else { first - 1 };
        self.go_to(target.max(1))
    }

    /// Goes to `page` (1-based, kept within the album): with two pages, to the pair
    /// that has it.
    pub fn go_to(&mut self, page: usize) -> Turn {
        if self.pages == 0 {
            return Turn::default();
        }
        let before = self.shown().1;
        self.page = page.clamp(1, self.pages);
        // With two pages, the user is on the second.
        self.page = self.shown().1;
        if self.page == before {
            return Turn::default();
        }
        let finished = !self.read && before < self.pages && self.page >= self.pages;
        if finished {
            self.read = true;
        }
        Turn {
            progress: Some(self.page),
            finished,
        }
    }

    /// Mark as read is offered near the end (the last tenth) of an album not read.
    pub fn offers_mark_read(&self) -> bool {
        !self.read && self.pages > 0 && self.shown().1 >= (self.pages * 9).div_ceil(10).max(1)
    }

    /// The pages to have ready: those shown, then those a turn either way shows, the
    /// next ones first.
    pub fn wanted(&self) -> Vec<usize> {
        if self.pages == 0 {
            return Vec::new();
        }
        let (first, last) = self.shown();
        let (behind, ahead) = if self.spread { (2, 4) } else { (1, AHEAD) };
        let mut pages: Vec<usize> = (first..=last).collect();
        pages.extend((last + 1..=last + ahead).filter(|p| *p <= self.pages));
        pages.extend((first.saturating_sub(behind).max(1)..first).rev());
        pages
    }
}

impl ServerCopy {
    /// Page `page` (1-based) of an album: its image, decrypted in an encrypted
    /// library. Needs the server: pages are not kept in the copy.
    pub async fn album_page(&self, library: &str, media: &Media, page: usize) -> Result<Vec<u8>> {
        let api = (self.mirror().library_api(library)).ok_or_else(not_connected)?;
        let query = MediaFileQuery {
            page: Some(u32::try_from(page).unwrap_or(u32::MAX)),
            ..Default::default()
        };
        api.get_media(media, &query).await
    }

    /// Saves the page the user reached in an album as its file's progress: in the
    /// copy at once, on the server once reached (the copy's action queue).
    pub async fn set_album_page(&self, library: &str, media: &str, page: usize) -> Result<()> {
        let action = Action::MediaProgress {
            media: media.to_owned(),
            progress: page as u64,
        };
        self.queue(library, vec![action]).await
    }
}

fn not_connected() -> crate::Error {
    crate::Error::Network {
        message: "Not connected to the server.".to_owned(),
        path: None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_right_to_left_spread_has_its_next_page_on_the_left() {
        let mut reader = AlbumReader::new(&album(5, Some(3)), false);
        reader.set_spread(true);
        assert_eq!(reader.laid_out(), vec![3, 4]);
        reader.set_direction(ReadingDirection::RightToLeft);
        assert_eq!(reader.laid_out(), vec![4, 3]);
        assert_eq!(reader.label(), "3–4 / 5", "the label reads in page order");
        reader.set_spread(false);
        assert_eq!(reader.laid_out(), vec![3]);
    }

    use crate::types::media::{FileType, Media};

    use super::{AlbumReader, ReadingDirection, Turn, is_album};

    fn album(pages: usize, progress: Option<usize>) -> Media {
        Media {
            id: "m1".into(),
            kind: FileType::Album,
            pages: Some(pages),
            progress,
            ..Default::default()
        }
    }

    #[test]
    fn an_album_opens_where_the_user_left_it() {
        assert_eq!(AlbumReader::new(&album(10, None), false).page(), 1);
        assert_eq!(AlbumReader::new(&album(10, Some(4)), false).page(), 4);
        assert_eq!(AlbumReader::new(&album(10, Some(99)), false).page(), 10);
        assert!(is_album(&album(10, None)));
        assert!(!is_album(&album(0, None)), "no pages to read");
    }

    #[test]
    fn an_albums_file_reads_in_the_app() {
        let item = crate::library::MediaItem {
            item: album(12, None),
            ..Default::default()
        };
        assert!(crate::app::books::BookFileRow::new(item).album);
    }

    #[test]
    fn two_pages_pair_in_file_order_an_odd_last_alone() {
        let mut reader = AlbumReader::new(&album(5, Some(4)), false);
        reader.set_spread(true);
        assert_eq!(reader.shown(), (3, 4));
        assert_eq!(reader.label(), "3–4 / 5");
        let turn = reader.next_page();
        assert_eq!(reader.shown(), (5, 5));
        assert_eq!(reader.label(), "5 / 5");
        assert_eq!(turn.progress, Some(5));
        assert!(!reader.has_next());
        reader.previous_page();
        reader.previous_page();
        assert_eq!(reader.shown(), (1, 2));
        assert_eq!(reader.page(), 2, "on the second of two");
        assert!(!reader.has_previous());
        assert_eq!(reader.previous_page(), Turn::default(), "nothing before");
    }

    #[test]
    fn reaching_the_last_page_marks_the_book_read_once() {
        let mut reader = AlbumReader::new(&album(3, None), false);
        assert!(!reader.next_page().finished);
        let turn = reader.next_page();
        assert_eq!(turn.progress, Some(3));
        assert!(turn.finished);
        // Back and forth again: read already.
        reader.previous_page();
        assert!(!reader.next_page().finished);
        // Reopened on its last page: not read by that.
        let mut reopened = AlbumReader::new(&album(3, Some(3)), false);
        assert_eq!(reopened.go_to(3), Turn::default());
        // A book read before is not marked again.
        let mut read = AlbumReader::new(&album(3, None), true);
        assert!(!read.go_to(3).finished);
    }

    #[test]
    fn mark_as_read_is_offered_in_the_last_tenth() {
        let mut reader = AlbumReader::new(&album(20, Some(10)), false);
        assert!(!reader.offers_mark_read());
        reader.go_to(18);
        assert!(reader.offers_mark_read());
        reader.set_read(true);
        assert!(!reader.offers_mark_read());
    }

    #[test]
    fn the_pages_shown_load_first_then_the_next_ones() {
        let mut reader = AlbumReader::new(&album(10, Some(5)), false);
        assert_eq!(reader.wanted(), [5, 6, 7, 8, 4]);
        reader.set_spread(true);
        assert_eq!(reader.wanted(), [5, 6, 7, 8, 9, 10, 4, 3]);
        reader.go_to(10);
        assert_eq!(reader.wanted(), [9, 10, 8, 7]);
    }
}
