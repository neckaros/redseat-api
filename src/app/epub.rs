//! What an EPUB file says of its book (feature `epub`, native): its title, authors,
//! series, ids, description and cover, for the form of an import
//! (`redseat_api::app::epub_import`). The rules are the web and phone apps' (`epub.ts`).
//!
//! An EPUB is a ZIP: `META-INF/container.xml` names its package document (OPF), whose
//! metadata is read here in the forms EPUB 2 (`opf:role`, `opf:scheme`, `<meta
//! name="cover">`, Calibre's series) and EPUB 3 (`<meta refines="#id" property="…">`)
//! give it. Its pages are not read.
//!
//! The file is not trusted. Only the entries needed are unpacked, in memory, one at a
//! time, and no more of each than its limit ([`MAX_XML`], [`MAX_COVER`]), whatever size
//! the archive claims. A document that declares entities is refused, so none expands.
//! A path in the archive is only compared with the names of its entries: nothing is
//! written to the disk.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read as _};
use std::path::Path;

use roxmltree::{Document, Node, ParsingOptions};
use zip::ZipArchive;

/// The most bytes an XML document of the package may unpack to.
pub const MAX_XML: u64 = 2 * 1024 * 1024;
/// The most bytes a cover may unpack to: a larger one is left out.
pub const MAX_COVER: u64 = 25 * 1024 * 1024;

/// Why a file was not read. Its text is what the app shows.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Error))]
pub enum EpubError {
    /// Not an EPUB, or a damaged one: `reason` says what is wrong with it, for a log.
    #[error("This file is not a valid EPUB.")]
    Invalid { reason: String },
    /// The file could not be read on this device.
    #[error("This file could not be read.")]
    File { reason: String },
}

/// The most nodes read for the text of one element: thousands of elements one in the
/// other would take minutes.
const MAX_INSIDE: usize = 1000;

fn invalid(reason: impl Into<String>) -> EpubError {
    EpubError::Invalid {
        reason: reason.into(),
    }
}

/// The picture of a book's cover.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct EpubCover {
    /// The image file's bytes, as they are in the EPUB.
    pub data: Vec<u8>,
    /// Its type as the EPUB says it: `image/jpeg`.
    pub mimetype: Option<String>,
}

/// What an EPUB says of its book.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct EpubInfos {
    /// Its title with its subtitle ("The Book: A Story"); without one, the file's name,
    /// else "Untitled book".
    pub title: String,
    /// The names of its authors, in order: not its translators, illustrators...
    pub authors: Vec<String>,
    pub series: Option<String>,
    /// Its place in the series: 2, 2.5.
    pub series_position: Option<f64>,
    /// Its language as written: "en", "fr-FR".
    pub language: Option<String>,
    /// Its publication date as written: "2024-05-12", "2024".
    pub published: Option<String>,
    /// The year in [`Self::published`].
    pub year: Option<u16>,
    /// Its ISBN-13, from an ISBN-10 too: only one the EPUB says is an ISBN and whose
    /// check digit is right.
    pub isbn13: Option<String>,
    pub publisher: Option<String>,
    /// Its description as plain text, on one line.
    pub description: Option<String>,
    /// All its identifiers, as written.
    pub identifiers: Vec<String>,
    /// Its cover: none when it is missing, unreadable or over [`MAX_COVER`].
    pub cover: Option<EpubCover>,
}

/// Reads the EPUB at `path`. `name` is the file's name, when it is not the path's (a
/// copy made for the import): it is the title of a book without one. It reads the disk
/// and unpacks: call it on a blocking thread.
pub fn read_epub(path: &Path, name: Option<&str>) -> Result<EpubInfos, EpubError> {
    let file = File::open(path).map_err(|error| EpubError::File {
        reason: error.to_string(),
    })?;
    let mut archive = Archive(ZipArchive::new(BufReader::new(file)).map_err(zip_error)?);
    let container = archive.xml("META-INF/container.xml")?;
    let package_path = package_path(&parse(&container)?)?;
    let package = archive.xml(&package_path)?;
    let package = parse(&package)?;
    let mut infos = metadata(&package);
    if infos.title.is_empty() {
        let own = path.file_name().map(|name| name.to_string_lossy());
        infos.title = title_of_file(name.or(own.as_deref()).unwrap_or_default());
    }
    infos.cover = cover_item(&package).and_then(|(href, mimetype)| {
        let data = archive.read(&resolved(&package_path, href), MAX_COVER);
        let data = data.ok().flatten().filter(|data| !data.is_empty())?;
        Some(EpubCover { data, mimetype })
    });
    Ok(infos)
}

fn zip_error(error: zip::result::ZipError) -> EpubError {
    match error {
        zip::result::ZipError::Io(error)
            if error.kind() != std::io::ErrorKind::UnexpectedEof
                && error.kind() != std::io::ErrorKind::InvalidData =>
        {
            EpubError::File {
                reason: error.to_string(),
            }
        }
        error => invalid(error.to_string()),
    }
}

/// The archive of an EPUB, its entries read one at a time.
struct Archive(ZipArchive<BufReader<File>>);

impl Archive {
    /// The bytes of the entry at `path` (as [`entry_path`] writes it); `None` when there
    /// is none, or when it unpacks to more than `limit`. What counts is what is really
    /// unpacked, not the size the archive claims.
    fn read(&mut self, path: &str, limit: u64) -> Result<Option<Vec<u8>>, EpubError> {
        let index =
            (self.0.file_names()).position(|name| name.is_ok_and(|name| entry_path(&name) == path));
        let Some(index) = index else {
            return Ok(None);
        };
        let entry = self.0.by_index(index).map_err(zip_error)?;
        let mut data = Vec::new();
        (entry.take(limit + 1).read_to_end(&mut data))
            .map_err(|error| zip_error(zip::result::ZipError::Io(error)))?;
        Ok((data.len() as u64 <= limit).then_some(data))
    }

    /// The text of an XML document it must have.
    fn xml(&mut self, path: &str) -> Result<String, EpubError> {
        let data = self.read(path, MAX_XML)?;
        let data = data.ok_or_else(|| invalid(format!("{path} is missing or too large")))?;
        declared(String::from_utf8_lossy(&data).into_owned())
    }
}

/// The most prefixes declared for a document that uses them without: real packages
/// miss one or two.
const MAX_DECLARED: usize = 8;

/// `text` with the prefixes it uses and never declares (`opf:role`, a common mistake the
/// other apps read past) declared on its root: they are not looked at here.
fn declared(mut text: String) -> Result<String, EpubError> {
    for _ in 0..MAX_DECLARED {
        let prefix = match parsed(&text)? {
            Err(roxmltree::Error::UnknownNamespace(prefix, _)) => prefix,
            _ => break,
        };
        let Some(at) = root_name_end(&text) else {
            break;
        };
        text.insert_str(at, &format!(" xmlns:{prefix}=\"{prefix}\""));
    }
    Ok(text)
}

/// Where the name of the root element ends: after the comments, the instructions and the
/// document type before it.
fn root_name_end(text: &str) -> Option<usize> {
    let mut at = 0;
    loop {
        at += text[at..].find('<')?;
        let rest = &text[at..];
        let end = match rest {
            _ if rest.starts_with("<!--") => "-->",
            _ if rest.starts_with("<?") => "?>",
            // A document type's own declarations each end this way.
            _ if rest.starts_with("<!") => ">",
            _ => {
                let name = rest.find(|c: char| c.is_whitespace() || c == '>' || c == '/')?;
                return Some(at + name);
            }
        };
        at += rest.find(end)? + end.len();
    }
}

/// A document type is allowed (some EPUB 2 packages have one), entities of its own are
/// not: a few lines of them expand to gigabytes. The parser reads nothing outside.
fn parsed(text: &str) -> Result<Result<Document<'_>, roxmltree::Error>, EpubError> {
    if text.contains("<!ENTITY") {
        return Err(invalid("a document declares entities"));
    }
    let options = ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    Ok(Document::parse_with_options(text, options))
}

fn parse(text: &str) -> Result<Document<'_>, EpubError> {
    parsed(text)?.map_err(|error| invalid(error.to_string()))
}

/// The path of an entry, as names are compared: percent signs decoded, `/` between
/// folders, none first.
fn entry_path(path: &str) -> String {
    let decoded = percent_decoded(path).replace('\\', "/");
    decoded.trim_start_matches('/').to_owned()
}

/// `text` with its `%20` decoded; as it is when they do not make a text.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let hex = (byte == b'%').then(|| text.get(at + 1..at + 3)).flatten();
        match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(decoded) => {
                out.push(decoded);
                at += 3;
            }
            None => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// The entry `href` names in a document at `base`, as [`entry_path`] writes it: `..`
/// never goes out of the archive.
fn resolved(base: &str, href: &str) -> String {
    // Before it is split: some are written `..\images\cover.jpg`.
    let href = percent_decoded(href).replace('\\', "/");
    let folder = match href.starts_with('/') {
        true => "",
        false => base.rsplit_once('/').map_or("", |(folder, _)| folder),
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in folder.split('/').chain(href.split('/')) {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// The elements of a document named `name`, whatever their prefix.
fn elements<'a, 'i>(document: &'a Document<'i>, name: &'a str) -> Vec<Node<'a, 'i>> {
    (document.descendants())
        .filter(|node| node.is_element() && node.tag_name().name() == name)
        .collect()
}

/// The attribute `name`, whatever its prefix, the one without a prefix first; `None`
/// when empty.
fn attribute<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    let named = |prefixed: bool| {
        (node.attributes())
            .filter(|a| a.name() == name && a.namespace().is_some() == prefixed)
            .map(|a| a.value())
            .find(|value| !value.is_empty())
    };
    named(false).or_else(|| named(true))
}

/// `text` with its spaces and line breaks as one space each; `None` when blank.
fn clean(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// The text in an element and those inside it, the first [`MAX_INSIDE`] at most.
fn text_of(node: Node<'_, '_>) -> Option<String> {
    let text: String = (node.descendants())
        .take(MAX_INSIDE)
        .filter(|node| node.is_text())
        .filter_map(|node| node.text())
        .collect();
    clean(&text)
}

/// The path of the package document `container.xml` names.
fn package_path(container: &Document<'_>) -> Result<String, EpubError> {
    (elements(container, "rootfile").into_iter())
        .filter(|root| {
            attribute(*root, "media-type").is_none_or(|t| t == "application/oebps-package+xml")
        })
        .find_map(|root| attribute(root, "full-path"))
        .map(|path| resolved("", path))
        .ok_or_else(|| invalid("the container names no package document"))
}

/// The `<meta>` of a package: EPUB 2's (`name`, `content`) and EPUB 3's (`property`,
/// which may refine another element).
struct Metas<'a, 'i> {
    all: Vec<Node<'a, 'i>>,
    /// Those that refine an element, by its id and what they say of it.
    refining: HashMap<(&'a str, &'a str), Node<'a, 'i>>,
}

impl<'a, 'i> Metas<'a, 'i> {
    fn new(package: &'a Document<'i>) -> Self {
        let all = elements(package, "meta");
        let mut refining = HashMap::new();
        for meta in &all {
            let id = attribute(*meta, "refines").and_then(|of| of.strip_prefix('#'));
            if let Some(key) = id.zip(meta_property(*meta)) {
                refining.entry(key).or_insert(*meta);
            }
        }
        Metas { all, refining }
    }

    /// The value of an EPUB 2 `<meta name="…" content="…">`.
    fn named(&self, name: &str) -> Option<String> {
        (self.all.iter())
            .find(|meta| attribute(**meta, "name").is_some_and(|n| n.eq_ignore_ascii_case(name)))
            .and_then(|meta| meta_value(*meta))
    }

    /// What an EPUB 3 `<meta refines="#id" property="…">` says of `node`.
    fn refined(&self, node: Node<'_, '_>, property: &str) -> Option<String> {
        let id = attribute(node, "id")?;
        (self.refining.get(&(id, property))).and_then(|meta| meta_value(*meta))
    }
}

/// A `<meta>`'s property without its prefix: `opf:role`, `http://…/role`.
fn meta_property<'a>(meta: Node<'a, '_>) -> Option<&'a str> {
    attribute(meta, "property")?.rsplit([':', '/']).next()
}

fn meta_value(meta: Node<'_, '_>) -> Option<String> {
    match attribute(meta, "content") {
        Some(content) => clean(content),
        None => text_of(meta),
    }
}

/// What the package says, but its cover. The title is empty when it has none.
fn metadata(package: &Document<'_>) -> EpubInfos {
    let metas = Metas::new(package);
    let first = |name: &str| elements(package, name).first().and_then(|e| text_of(*e));
    let identifiers = elements(package, "identifier");
    let published = first("date");
    let (series, series_position) = series(&metas);
    EpubInfos {
        title: title(package, &metas),
        authors: authors(package, &metas),
        series,
        series_position,
        language: first("language"),
        year: published.as_deref().and_then(year_in),
        published,
        isbn13: (identifiers.iter()).find_map(|identifier| isbn13(*identifier, &metas)),
        publisher: first("publisher"),
        description: (first("description")).and_then(|description| plain_text(&description)),
        identifiers: distinct(identifiers.iter().filter_map(|e| text_of(*e))),
        cover: None,
    }
}

/// Each value once, in order.
fn distinct(values: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values.filter(|value| seen.insert(value.clone())).collect()
}

/// The main title, with the subtitle unless it says it already.
fn title(package: &Document<'_>, metas: &Metas<'_, '_>) -> String {
    let titles = elements(package, "title");
    let of_type = |kind: &str| {
        (titles.iter()).find(|title| metas.refined(**title, "title-type").as_deref() == Some(kind))
    };
    let main = of_type("main").or(titles.first()).and_then(|t| text_of(*t));
    let subtitle = of_type("subtitle").and_then(|t| text_of(*t));
    match (main, subtitle) {
        (Some(main), Some(subtitle)) if !main.to_lowercase().contains(&subtitle.to_lowercase()) => {
            format!("{main}: {subtitle}")
        }
        (main, _) => main.unwrap_or_default(),
    }
}

/// The title of a book without one: its file's name.
fn title_of_file(name: &str) -> String {
    let stem = match name.len().checked_sub(".epub".len()) {
        Some(at) if (name.get(at..)).is_some_and(|end| end.eq_ignore_ascii_case(".epub")) => {
            &name[..at]
        }
        _ => name,
    };
    clean(stem).unwrap_or_else(|| "Untitled book".to_owned())
}

/// Those who created it as authors, or in no role said.
fn authors(package: &Document<'_>, metas: &Metas<'_, '_>) -> Vec<String> {
    let creators = elements(package, "creator");
    let authors = creators.iter().filter(|creator| {
        let role = (metas.refined(**creator, "role"))
            .or_else(|| attribute(**creator, "role").map(str::to_owned));
        role.is_none_or(|role| {
            let role = role.to_lowercase();
            role == "aut" || role.ends_with("/aut") || role.contains("author")
        })
    });
    distinct(authors.filter_map(|creator| text_of(*creator)))
}

/// The series and the place in it: EPUB 3's collection, else Calibre's.
fn series(metas: &Metas<'_, '_>) -> (Option<String>, Option<f64>) {
    let collection = (metas.all.iter()).find(|meta| {
        meta_property(**meta) == Some("belongs-to-collection")
            && metas.refined(**meta, "collection-type").as_deref() == Some("series")
    });
    let name =
        (collection.and_then(|meta| meta_value(*meta))).or_else(|| metas.named("calibre:series"));
    let position = (collection.and_then(|meta| metas.refined(*meta, "group-position")))
        .or_else(|| metas.named("calibre:series_index"))
        .and_then(|position| position.parse::<f64>().ok())
        .filter(|position| position.is_finite() && *position >= 0.);
    (name, position)
}

/// The first year from 1000 to 2199 written alone in `date`: "2024-05-12", "May 2024".
fn year_in(date: &str) -> Option<u16> {
    (date.split(|c: char| !c.is_alphanumeric() && c != '_'))
        .filter(|word| word.len() == 4 && word.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|word| word.parse().ok())
        .find(|year| (1000..2200).contains(year))
}

/// How an identifier is written, when it is an ISBN.
#[derive(Debug, Clone, Copy, PartialEq)]
enum IsbnKind {
    Isbn10,
    Isbn13,
    Either,
}

/// The kind a scheme or a type names: "ISBN", "ISBN-13", ONIX's "02" and "15".
fn isbn_label(label: &str) -> Option<IsbnKind> {
    let label: String = (label.chars())
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match label.as_str() {
        "isbn10" | "02" => Some(IsbnKind::Isbn10),
        "isbn13" | "15" => Some(IsbnKind::Isbn13),
        "isbn" => Some(IsbnKind::Either),
        _ => None,
    }
}

/// `text` after `prefix`, whatever its case.
fn after<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let start = text.get(..prefix.len())?;
    (start.eq_ignore_ascii_case(prefix)).then(|| &text[prefix.len()..])
}

/// The kind the start of an identifier says ("urn:isbn:…", "ISBN-10: …"), and what
/// comes after it.
fn isbn_prefix(value: &str) -> (Option<IsbnKind>, &str) {
    if let Some(rest) = after(value, "urn:isbn:") {
        return (Some(IsbnKind::Either), rest);
    }
    let labels = [
        ("isbn-10", IsbnKind::Isbn10),
        ("isbn10", IsbnKind::Isbn10),
        ("isbn-13", IsbnKind::Isbn13),
        ("isbn13", IsbnKind::Isbn13),
        ("isbn", IsbnKind::Either),
    ];
    (labels.into_iter())
        .find_map(|(label, kind)| {
            let rest = after(value, label)?;
            (rest.starts_with([':', ' '])).then_some((Some(kind), rest))
        })
        .unwrap_or((None, value))
}

/// The ISBN-13 of an identifier the package says is an ISBN: by its scheme, else its
/// type, else the way it is written. `None` when a check digit is wrong.
fn isbn13(identifier: Node<'_, '_>, metas: &Metas<'_, '_>) -> Option<String> {
    let value = text_of(identifier)?;
    let (written, rest) = isbn_prefix(&value);
    let kind = match attribute(identifier, "scheme") {
        Some(scheme) => isbn_label(scheme),
        None => match metas.refined(identifier, "identifier-type") {
            Some(kind) => isbn_label(&kind),
            None => written,
        },
    }?;
    let code: String = (rest.chars())
        .map(|c| c.to_ascii_uppercase())
        .filter(|c| c.is_ascii_digit() || *c == 'X')
        .collect();
    if kind != IsbnKind::Isbn10 && is_isbn13(&code) {
        return Some(code);
    }
    if kind == IsbnKind::Isbn13 || !is_isbn10(&code) {
        return None;
    }
    let mut code = format!("978{}", &code[..9]);
    code.push(check_digit(&code)?);
    Some(code)
}

/// The last digit of the ISBN-13 that starts with these 12.
fn check_digit(twelve: &str) -> Option<char> {
    let sum: u32 = (twelve.chars().take(12).enumerate())
        .filter_map(|(at, c)| Some(c.to_digit(10)? * if at % 2 == 0 { 1 } else { 3 }))
        .sum();
    char::from_digit((10 - sum % 10) % 10, 10)
}

fn is_isbn13(code: &str) -> bool {
    code.len() == 13
        && code.bytes().all(|b| b.is_ascii_digit())
        && code.chars().last() == check_digit(code)
}

fn is_isbn10(code: &str) -> bool {
    let digits: Vec<u32> = (code.chars().enumerate())
        .filter_map(|(at, c)| match c {
            'X' if at == 9 => Some(10),
            c => c.to_digit(10),
        })
        .collect();
    let sum: u32 = (digits.iter().zip((1..=10).rev()))
        .map(|(digit, weight)| digit * weight)
        .sum();
    code.len() == 10 && digits.len() == 10 && sum.is_multiple_of(11)
}

/// A description's text: its HTML tags left out, its characters written as `&amp;` or
/// `&#8217;` read.
fn plain_text(html: &str) -> Option<String> {
    let mut text = String::with_capacity(html.len());
    let mut rest = html;
    // Whether a tag may still end: looked for once more after each `<` alone, a megabyte
    // of them would take minutes.
    let mut ends = true;
    while let Some(at) = rest.find(['<', '&']) {
        text.push_str(&rest[..at]);
        rest = &rest[at..];
        let (read, end) = match rest.starts_with('<') {
            true => {
                let end = ends.then(|| rest.find('>')).flatten();
                ends = end.is_some();
                (Some(' '), end)
            }
            // The longest is `&#1114111;`.
            false => match rest.bytes().take(12).position(|b| b == b';') {
                Some(end) => (character(&rest[1..end]), Some(end)),
                None => (None, None),
            },
        };
        match (read, end) {
            (Some(read), Some(end)) => {
                text.push(read);
                rest = &rest[end + 1..];
            }
            // Written as it is: "a < b", "Q&A".
            _ => {
                text.push_str(&rest[..1]);
                rest = &rest[1..];
            }
        }
    }
    text.push_str(rest);
    clean(&text)
}

/// The character `name` writes in HTML, between `&` and `;`.
fn character(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse().ok()?,
        };
        return char::from_u32(code).filter(|c| *c != '\0');
    }
    Some(match name.to_ascii_lowercase().as_str() {
        "nbsp" => ' ',
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => return None,
    })
}

/// The cover's path in the package and its type: EPUB 3's `cover-image`, else the item
/// EPUB 2's `<meta name="cover">` names, else an image with "cover" in its name.
fn cover_item<'a>(package: &'a Document<'_>) -> Option<(&'a str, Option<String>)> {
    let items: Vec<_> = (elements(package, "item").into_iter())
        // Never the page that shows the cover.
        .filter(|item| attribute(*item, "media-type").is_none_or(|t| t.starts_with("image/")))
        .filter_map(|item| Some((item, attribute(item, "href")?)))
        .collect();
    let named = Metas::new(package).named("cover");
    let of = |rule: &dyn Fn(Node<'_, '_>, &str) -> bool| {
        items.iter().find(|(item, href)| rule(*item, href)).copied()
    };
    let found = of(&|item, _| {
        attribute(item, "properties")
            .is_some_and(|all| all.split_whitespace().any(|one| one == "cover-image"))
    })
    .or_else(|| of(&|item, _| named.is_some() && attribute(item, "id") == named.as_deref()))
    .or_else(|| {
        of(&|_, href| (href.split(['/', '_', '.', '-'])).any(|p| p.eq_ignore_ascii_case("cover")))
    });
    found.map(|(item, href)| (href, attribute(item, "media-type").map(str::to_owned)))
}

#[cfg(test)]
pub(crate) mod tests;
