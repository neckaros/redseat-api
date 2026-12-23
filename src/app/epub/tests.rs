//! EPUB files built here: the forms EPUB 2 and 3 give their metadata in, then broken and
//! hostile ones.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use zip::write::SimpleFileOptions;

use super::{EpubCover, EpubError, EpubInfos, MAX_COVER, MAX_XML, read_epub};

const CONTAINER: &str = r#"<?xml version="1.0"?>
    <container xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
        <rootfiles><rootfile full-path="OEBPS/content.opf"
            media-type="application/oebps-package+xml"/></rootfiles>
    </container>"#;

/// A file of a test, removed at its end.
pub(crate) struct TempFile(pub(crate) PathBuf);

impl TempFile {
    pub(crate) fn new(name: &str, data: &[u8]) -> TempFile {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("redseat-epub-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, data).unwrap();
        TempFile(path)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

/// A ZIP of `entries`, deflated.
pub(crate) fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        zip.start_file(*name, options).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// An EPUB whose package holds `metadata` and `manifest`, and whose cover is `cover`.
pub(crate) fn epub_of(metadata: &str, manifest: &str, cover: &[u8]) -> Vec<u8> {
    let package = format!(
        r##"<?xml version="1.0"?>
        <package xmlns="http://www.idpf.org/2007/opf" xmlns:opf="http://www.idpf.org/2007/opf"
            xmlns:dc="http://purl.org/dc/elements/1.1/">
            <metadata>{metadata}</metadata><manifest>{manifest}</manifest>
        </package>"##
    );
    zip_of(&[
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", CONTAINER.as_bytes()),
        ("OEBPS/content.opf", package.as_bytes()),
        ("OEBPS/images/cover.jpg", cover),
    ])
}

fn read(data: &[u8]) -> Result<EpubInfos, EpubError> {
    read_epub(&TempFile::new("My file.epub", data).0, None)
}

fn infos(metadata: &str) -> EpubInfos {
    read(&epub_of(metadata, "", b"")).unwrap()
}

/// An EPUB whose package document is `package` as it is.
fn packaged(package: &str) -> Result<EpubInfos, EpubError> {
    read(&zip_of(&[
        ("META-INF/container.xml", CONTAINER.as_bytes()),
        ("OEBPS/content.opf", package.as_bytes()),
    ]))
}

const EPUB3_COVER: &str = r#"<item id="cover" href="images/cover.jpg" media-type="image/jpeg"
    properties="cover-image"/>"#;

#[test]
fn reads_an_epub_3_and_its_cover() {
    let metadata = r##"
        <dc:title id="title">The Book</dc:title>
        <meta refines="#title" property="title-type">main</meta>
        <dc:title id="subtitle">A Story</dc:title>
        <meta refines="#subtitle" property="title-type">subtitle</meta>
        <dc:creator id="author">Ada   Author</dc:creator>
        <meta refines="#author" property="role">aut</meta>
        <dc:creator id="translator">Tom Translator</dc:creator>
        <meta refines="#translator" property="role">trl</meta>
        <dc:language>en</dc:language>
        <dc:date>2024-05-12</dc:date>
        <dc:identifier>urn:isbn:978-1-4028-9462-6</dc:identifier>
        <dc:publisher>RedSeat Press</dc:publisher>
        <dc:description>&lt;p&gt;A &lt;strong&gt;useful&lt;/strong&gt; synopsis.&lt;/p&gt;</dc:description>
        <meta id="series" property="belongs-to-collection">Great Series</meta>
        <meta refines="#series" property="collection-type">series</meta>
        <meta refines="#series" property="group-position">2.5</meta>"##;
    assert_eq!(
        read(&epub_of(metadata, EPUB3_COVER, &[1, 2, 3])).unwrap(),
        EpubInfos {
            title: "The Book: A Story".into(),
            authors: vec!["Ada Author".into()],
            series: Some("Great Series".into()),
            series_position: Some(2.5),
            language: Some("en".into()),
            published: Some("2024-05-12".into()),
            year: Some(2024),
            isbn13: Some("9781402894626".into()),
            publisher: Some("RedSeat Press".into()),
            description: Some("A useful synopsis.".into()),
            identifiers: vec!["urn:isbn:978-1-4028-9462-6".into()],
            cover: Some(EpubCover {
                data: vec![1, 2, 3],
                mimetype: Some("image/jpeg".into()),
            }),
        }
    );
}

#[test]
fn reads_an_epub_2_with_calibre_s_series() {
    let metadata = r#"
        <dc:title>Legacy Book</dc:title>
        <dc:creator opf:role="aut">Ada Author</dc:creator>
        <dc:creator opf:role="ill">Ivy Illustrator</dc:creator>
        <dc:creator>Bob Author</dc:creator>
        <dc:creator>Ada Author</dc:creator>
        <dc:identifier>ISBN 0-306-40615-2</dc:identifier>
        <meta name="calibre:series" content="Legacy Series"/>
        <meta name="calibre:series_index" content="3"/>
        <meta name="cover" content="cover-image"/>"#;
    let manifest = r#"<item id="page" href="cover.xhtml" media-type="application/xhtml+xml"/>
        <item id="cover-image" href="images/cover.jpg" media-type="image/jpeg"/>"#;
    let infos = read(&epub_of(metadata, manifest, &[1, 2, 3])).unwrap();
    assert_eq!(infos.title, "Legacy Book");
    assert_eq!(infos.authors, ["Ada Author", "Bob Author"]);
    assert_eq!(infos.series.as_deref(), Some("Legacy Series"));
    assert_eq!(infos.series_position, Some(3.0));
    assert_eq!(infos.isbn13.as_deref(), Some("9780306406157"));
    assert_eq!(infos.cover.unwrap().data, [1, 2, 3]);
}

#[test]
fn only_an_identifier_said_to_be_an_isbn_and_right_is_one() {
    let typed = r##"
        <dc:identifier>9781402894626</dc:identifier>
        <dc:identifier opf:scheme="ISBN">9781402894625</dc:identifier>
        <dc:identifier id="valid">0-306-40615-2</dc:identifier>
        <meta refines="#valid" property="identifier-type" scheme="onix:codelist5">02</meta>"##;
    let read = infos(typed);
    assert_eq!(read.isbn13.as_deref(), Some("9780306406157"));
    assert_eq!(read.identifiers.len(), 3, "all are kept as written");
    let malformed = r#"
        <dc:identifier>urn:isbn:0-306-40615-3</dc:identifier>
        <dc:identifier opf:scheme="ISBN-13">9781402894625</dc:identifier>
        <dc:identifier opf:scheme="UUID">9781402894626</dc:identifier>
        <dc:identifier opf:scheme="ISBN">X306406152</dc:identifier>
        <dc:identifier opf:scheme="ISBN">été</dc:identifier>"#;
    assert_eq!(infos(malformed).isbn13, None);
    for (written, isbn) in [
        ("ISBN-13: 978-1-4028-9462-6", "9781402894626"),
        ("isbn10:0306406152", "9780306406157"),
        ("ISBN 0-8044-2957-X", "9780804429573"),
    ] {
        let read = infos(&format!("<dc:identifier>{written}</dc:identifier>"));
        assert_eq!(read.isbn13.as_deref(), Some(isbn), "{written}");
    }
}

#[test]
fn a_subtitle_the_title_says_is_not_said_twice() {
    let metadata = r##"
        <dc:title id="s">a story</dc:title>
        <meta refines="#s" property="title-type">subtitle</meta>
        <dc:title id="t">The Book, A Story</dc:title>
        <meta refines="#t" property="title-type">main</meta>"##;
    assert_eq!(infos(metadata).title, "The Book, A Story");
}

#[test]
fn a_book_without_a_title_has_its_file_s_name() {
    assert_eq!(infos("<dc:title>  </dc:title>").title, "My file");
    let named = |name: &str| {
        let file = TempFile::new("copy.tmp", &epub_of("", "", b""));
        read_epub(&file.0, Some(name)).unwrap().title
    };
    assert_eq!(named("The Name.EPUB"), "The Name");
    assert_eq!(named("été"), "été");
    assert_eq!(named(".epub"), "Untitled book");
}

#[test]
fn dates_descriptions_and_places_read_as_they_are_written() {
    for (date, year) in [
        ("2019", Some(2019)),
        ("May 1887", Some(1887)),
        ("2011-03-01T00:00:00+00:00", Some(2011)),
        ("0101-01-01", None),
        ("20190302", None),
        ("2300", None),
    ] {
        let read = infos(&format!("<dc:date>{date}</dc:date>"));
        assert_eq!(read.year, year, "{date}");
        assert_eq!(read.published.as_deref(), Some(date));
    }
    let description = "&lt;div&gt;Q&amp;amp;A &amp;#8212; it&amp;#x2019;s 1 &lt; 2,&amp;nbsp;R&amp;D\n\
                       &amp;unknown; &amp;#0;é&lt;br/&gt;end&lt;/div&gt;";
    let read = infos(&format!("<dc:description>{description}</dc:description>"));
    assert_eq!(
        read.description.as_deref(),
        // From "< 2" to the next ">" reads as a tag, as in the web app.
        Some("Q&A \u{2014} it\u{2019}s 1 end")
    );
    let read = infos(
        "<dc:description>&lt;p&gt;R&amp;amp;D: 3 &amp;lt; 4 &amp;what; 5&lt;/p&gt;</dc:description>",
    );
    assert_eq!(read.description.as_deref(), Some("R&D: 3 < 4 &what; 5"));
    for (place, expected) in [
        ("1", Some(1.0)),
        ("NaN", None),
        ("inf", None),
        ("one", None),
        ("-1", None),
    ] {
        let read = infos(&format!(
            r#"<meta name="calibre:series_index" content="{place}"/>"#
        ));
        assert_eq!(read.series_position, expected, "{place}");
    }
}

#[test]
fn the_cover_is_found_by_its_property_its_id_or_its_name() {
    let cover = |metadata: &str, manifest: &str| {
        (read(&epub_of(metadata, manifest, &[7])).unwrap().cover).map(|cover| cover.data)
    };
    let named = r#"<item id="a" href="text.xhtml"/><item id="b" href="images/cover.jp%67"/>"#;
    assert_eq!(cover("", named), Some(vec![7]));
    // The page of the cover is not its picture.
    let page = r#"<item id="a" href="cover.xhtml" media-type="application/xhtml+xml"/>"#;
    assert_eq!(cover("", page), None);
    assert_eq!(
        cover("", r#"<item id="a" href="images/discover.jpg"/>"#),
        None
    );
    // A path is one of the archive: nothing outside is read.
    let up = r#"<item href="../../../OEBPS/./images\cover.jpg" properties="nav cover-image"/>"#;
    assert_eq!(cover("", up), Some(vec![7]));
    let windows = r#"<item href="..\OEBPS\images\cover.jpg" properties="cover-image"/>"#;
    assert_eq!(cover("", windows), Some(vec![7]));
    let absolute = r#"<item href="/OEBPS/images/cover.jpg" properties="cover-image"/>"#;
    assert_eq!(cover("", absolute), Some(vec![7]));
    let missing = r#"<item href="../../../../etc/passwd" properties="cover-image"/>"#;
    assert_eq!(cover("", missing), None);
}

fn is_invalid(result: Result<EpubInfos, EpubError>) -> bool {
    matches!(result, Err(EpubError::Invalid { .. }))
}

#[test]
fn a_file_that_is_not_an_epub_is_refused() {
    let error = read(b"not an epub").unwrap_err();
    assert_eq!(error.to_string(), "This file is not a valid EPUB.");
    for data in [
        Vec::new(),
        b"PK\x03\x04 then nothing".to_vec(),
        zip_of(&[("page.txt", b"text")]),
        zip_of(&[("META-INF/container.xml", b"<container/>")]),
        // It names a package that is not there.
        zip_of(&[("META-INF/container.xml", CONTAINER.as_bytes())]),
    ] {
        assert!(is_invalid(read(&data)));
    }
    assert!(is_invalid(packaged("<package><metadata>")));
    assert!(is_invalid(packaged("")));
    let missing = read_epub(Path::new("no such folder/a.epub"), None).unwrap_err();
    assert_eq!(missing.to_string(), "This file could not be read.");
    // Cut short anywhere: an error or what could be read, never a panic.
    let whole = epub_of("<dc:title>T</dc:title>", EPUB3_COVER, &[9; 300]);
    for length in (0..whole.len()).step_by(37) {
        assert!(read(&whole[..length]).is_err(), "{length}");
    }
    // Any byte changed too.
    for at in 0..whole.len() {
        let mut damaged = whole.clone();
        damaged[at] ^= 0x55;
        let _ = read(&damaged);
    }
}

#[test]
fn the_package_is_found_as_its_container_writes_it() {
    for path in [
        "./OEBPS/content.opf",
        "/OEBPS/content.opf",
        r"OEBPS\content.opf",
    ] {
        let container = CONTAINER.replace("OEBPS/content.opf", path);
        let data = zip_of(&[
            ("META-INF/container.xml", container.as_bytes()),
            ("OEBPS/content.opf", b"<package><title>T</title></package>"),
        ]);
        assert_eq!(read(&data).unwrap().title, "T", "{path}");
    }
}

#[test]
fn a_document_type_is_read_but_not_its_entities() {
    let title = |doctype: &str, title: &str| {
        packaged(&format!(
            r#"<?xml version="1.0"?>{doctype}<package><title>{title}</title></package>"#
        ))
    };
    let doctype = r#"<!DOCTYPE package PUBLIC "+//ISBN 0-9673008-1-9//DTD OEB 1.2 Package//EN"
        "http://openebook.org/dtds/oeb-1.2/oebpkg12.dtd">"#;
    assert_eq!(title(doctype, "Old").unwrap().title, "Old");
    let laughs = r#"<!DOCTYPE package [<!ENTITY a "ha"><!ENTITY b "&a;&a;&a;&a;">]>"#;
    assert!(is_invalid(title(laughs, "&b;")));
    // A prefix used and never declared is read past, one or two of them.
    let undeclared = title("", r#"One</title><a:b c:d="e"/><title>Two"#);
    assert_eq!(undeclared.unwrap().title, "One");
    let before = r#"<!DOCTYPE package [<!ELEMENT a ANY>]><?of <tool>?><!-- <old>a > b</old> -->"#;
    let undeclared = title(before, r#"One</title><a:b/><title>Two"#);
    assert_eq!(undeclared.unwrap().title, "One");
    // A megabyte said ten thousand times.
    let blow_up = format!(
        r#"<!DOCTYPE package [<!ENTITY a "{}">]>"#,
        "a".repeat(1024 * 1024)
    );
    assert!(is_invalid(title(&blow_up, &"&a;".repeat(10_000))));
}

/// `data` with the size every header claims for the entry `name` changed to `claimed`.
fn claiming(mut data: Vec<u8>, name: &str, claimed: u32) -> Vec<u8> {
    // The offsets of the unpacked size and of the name in a local header, then in the
    // central directory's.
    for (signature, size, name_at) in [(b"PK\x03\x04", 22, 30), (b"PK\x01\x02", 24, 46)] {
        let at = (0..data.len() - name_at - name.len())
            .find(|at| {
                &data[*at..at + 4] == signature
                    && &data[at + name_at..at + name_at + name.len()] == name.as_bytes()
            })
            .unwrap();
        data[at + size..at + size + 4].copy_from_slice(&claimed.to_le_bytes());
    }
    data
}

#[test]
fn an_entry_is_measured_by_what_it_unpacks_to() {
    let name = "OEBPS/images/cover.jpg";
    let too_large = vec![0; MAX_COVER as usize + 1];
    let epub = epub_of("<dc:title>T</dc:title>", EPUB3_COVER, &too_large);
    assert!(epub.len() < 100_000, "it unpacks to a lot more");
    for data in [epub.clone(), claiming(epub, name, 10)] {
        let infos = read(&data).unwrap();
        assert_eq!(infos.title, "T", "a cover too large is no cover");
        assert_eq!(infos.cover, None);
    }
    let largest = epub_of("", EPUB3_COVER, &too_large[1..]);
    let cover = read(&largest).unwrap().cover.unwrap();
    assert_eq!(cover.data.len() as u64, MAX_COVER);

    let package = format!(
        "<package><title>T</title>{}</package>",
        " ".repeat(MAX_XML as usize)
    );
    let epub = zip_of(&[
        ("META-INF/container.xml", CONTAINER.as_bytes()),
        ("OEBPS/content.opf", package.as_bytes()),
    ]);
    assert!(is_invalid(read(&epub)));
    assert!(is_invalid(read(&claiming(epub, "OEBPS/content.opf", 10))));
}

#[test]
fn a_document_made_to_be_slow_is_read_fast() {
    let started = Instant::now();
    let nested = |name: &str| {
        let count = MAX_XML as usize / (2 * name.len() + 5) - 10;
        format!(
            "{}{}",
            format!("<{name}>").repeat(count),
            format!("</{name}>").repeat(count)
        )
    };
    // Elements one in the other, as deep as the limit lets them be.
    let _ = packaged(&nested("a"));
    let _ = packaged(&format!("<package>{}</package>", nested("creator")));
    // Many creators, each refined.
    let many: String = (0..20_000)
        .map(|n| {
            format!(r##"<creator id="c{n}">A{n}</creator><meta refines="#c{n}" property="r"/>"##)
        })
        .collect();
    let infos = packaged(&format!("<package>{many}</package>")).unwrap();
    assert_eq!(infos.authors.len(), 20_000);
    // Tags that never end.
    let open = "&lt;".repeat(MAX_XML as usize / 4 - 100);
    let _ = packaged(&format!("<p><description>{open}</description></p>")).unwrap();
    let open = "<".repeat(MAX_XML as usize - 100);
    let _ = packaged(&format!(
        "<p><description><![CDATA[{open}]]></description></p>"
    ))
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(20));
}
