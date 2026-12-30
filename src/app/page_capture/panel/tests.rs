use serde_json::json;

use super::*;

const PAGE: &str = "https://site.example/post/1";

fn panel() -> PagePanel {
    let mut panel = PagePanel::new(PageParsers::default());
    panel.opened(PAGE);
    panel
}

fn plugin(name: &str) -> PagePlugin {
    PagePlugin {
        id: name.to_owned(),
        name: name.to_owned(),
        domains: vec!["site.example".to_owned()],
    }
}

/// What the page posts as it loads a file.
fn load(panel: &mut PagePanel, name: &str, mime: &str, size: u64) -> PageTold {
    let told = json!({"redseat": "media", "url": format!("https://cdn.example/{name}"),
        "status": 200, "type": mime, "size": size, "document": PAGE});
    panel.told(&told.to_string())
}

fn read(panel: &mut PagePanel, url: &str, title: &str) -> bool {
    panel.read(&json!({"url": url, "title": title, "values": {}}).to_string())
}

fn upload(id: &str, status: UploadStatus) -> Upload {
    Upload {
        id: id.to_owned(),
        library: "photos".to_owned(),
        filename: "File".to_owned(),
        status,
        media: None,
        current: None,
        total: None,
        remaining: None,
        status_text: "Downloading · 42%".to_owned(),
        progress: None,
        sent_here: true,
        files: Vec::new(),
    }
}

fn page(view: &PagePanelView) -> &PageAdd {
    view.page.as_ref().expect("the page's add")
}

fn names(section: &FoundSection) -> Vec<&str> {
    let files = section.files.iter();
    files.map(|file| file.media.name.as_str()).collect()
}

#[test]
fn the_files_are_listed_by_kind_without_the_small_ones() {
    let mut panel = panel();
    let empty = panel.view(&[]);
    assert!(empty.empty.is_some() && empty.count == 0);

    load(&mut panel, "icon.png", "image/png", 900);
    let view = panel.view(&[]);
    assert_eq!(view.empty.as_deref(), Some("Only small files so far."));
    assert_eq!(view.show_small, "Show Small Files (1)");

    load(
        &mut panel,
        "main.m3u8",
        "application/vnd.apple.mpegurl",
        700,
    );
    load(&mut panel, "c.mp4", "video/mp4", 9_000_000);
    load(&mut panel, "a.jpg", "image/jpeg", 300_000);
    load(&mut panel, "b.jpg", "image/jpeg", 400_000);
    panel.set_order(FoundOrder::Size);
    let view = panel.view(&[]);
    let labels: Vec<&str> = view.sections.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(labels, ["Images (2)", "Videos (1)", "Playlists (1)"]);
    assert_eq!(names(&view.sections[0]), ["b.jpg", "a.jpg"]);
    assert_eq!((view.count, view.empty), (4, None));
    let measured = |section: usize| view.sections[section].files[0].measured.clone();
    assert_eq!(measured(0).as_deref(), Some("391 KB"));
    assert_eq!(measured(2), None, "a playlist's size is not its video's");

    panel.set_show_small(true);
    let view = panel.view(&[]);
    assert_eq!(names(&view.sections[0]), ["b.jpg", "a.jpg", "icon.png"]);
    assert_eq!(view.show_small, "Show Small Files");
}

#[test]
fn the_files_chosen_go_in_the_page_s_order() {
    let mut panel = panel();
    for name in ["a.jpg", "b.jpg"] {
        load(&mut panel, name, "image/jpeg", 300_000);
    }
    load(&mut panel, "c.mp4", "video/mp4", 9_000_000);
    load(&mut panel, "icon.png", "image/png", 900);
    let url = |name: &str| format!("https://cdn.example/{name}");
    assert_eq!(panel.view(&[]).add_picked, None);

    panel.pick(&url("b.jpg"));
    assert!(!panel.view(&[]).album_of_picked, "one picture is no album");
    panel.pick(&url("a.jpg"));
    let view = panel.view(&[]);
    assert_eq!(view.add_picked.as_deref(), Some("Add 2"));
    assert!(view.album_of_picked);
    assert_eq!(view.sections[0].picked, 2);
    assert_eq!(
        panel.picked(true),
        Pick::Medias {
            urls: vec![url("a.jpg"), url("b.jpg")],
            album: true
        }
    );
    // A video is no album's.
    panel.pick(&url("c.mp4"));
    assert!(!panel.view(&[]).album_of_picked);

    panel.pick_all(FoundKind::Image, false);
    panel.pick(&url("c.mp4"));
    assert_eq!(panel.view(&[]).add_picked, None);

    // One no longer listed isn't chosen; nor is any on another page.
    panel.set_show_small(true);
    panel.pick_all(FoundKind::Image, true);
    assert_eq!(panel.view(&[]).add_picked.as_deref(), Some("Add 3"));
    panel.set_show_small(false);
    assert_eq!(panel.view(&[]).add_picked.as_deref(), Some("Add 2"));
    panel.opened("https://site.example/post/2");
    assert_eq!(panel.view(&[]).add_picked, None);
}

#[test]
fn a_file_that_leaves_the_list_is_no_longer_chosen() {
    let mut panel = panel();
    let url = "https://cdn.example/a.jpg";
    let unknown = json!({"redseat": "media", "url": url, "tag": "image"});
    panel.told(&unknown.to_string());
    panel.pick(url);
    assert_eq!(panel.view(&[]).add_picked.as_deref(), Some("Add 1"));
    // Its size comes later: it is a small one.
    load(&mut panel, "a.jpg", "image/jpeg", 900);
    assert_eq!(panel.view(&[]).add_picked, None);
}

#[test]
fn an_album_is_added_once_all_its_files_are() {
    let mut panel = panel();
    for name in ["a.jpg", "b.jpg"] {
        load(&mut panel, name, "image/jpeg", 300_000);
    }
    let stand = |panel: &PagePanel, uploads: &[Upload]| panel.album_stand(&panel.listed(), uploads);
    let add = |panel: &mut PagePanel, name: &str, id: &str| {
        let url = format!("https://cdn.example/{name}");
        panel.capture.uploads.insert(url, id.to_owned());
    };
    add(&mut panel, "a.jpg", "1");
    let added = upload("1", UploadStatus::Added);
    assert_eq!(stand(&panel, std::slice::from_ref(&added)), None);
    add(&mut panel, "b.jpg", "2");
    for (status, album) in [
        (UploadStatus::Downloading, AddStand::Adding),
        (UploadStatus::Failed("no".into()), AddStand::Failed),
        (UploadStatus::Duplicate("m".into()), AddStand::Added),
    ] {
        let uploads = [added.clone(), upload("2", status)];
        assert_eq!(stand(&panel, &uploads), Some(album));
    }
}

#[test]
fn a_title_the_user_wrote_stays_until_another_page() {
    let mut panel = panel();
    assert!(read(&mut panel, PAGE, "A post"));
    assert_eq!(panel.view(&[]).title, "A post");
    panel.set_title("Mine");
    let visit = panel.visit();
    read(&mut panel, PAGE, "A post (2)");
    assert_eq!((panel.title(), panel.visit()), ("Mine", visit));
    // Written back as the page's, it follows the page again.
    panel.set_title("A post (2)");
    read(&mut panel, PAGE, "A post (3)");
    assert_eq!(panel.title(), "A post (3)");

    // The address changed in place, as told or as read.
    panel.set_title("Mine");
    assert!(!panel.moved(PAGE));
    // The same page, as typed and as the page says it.
    panel.opened("HTTPS://Site.example");
    panel.set_title("Mine");
    assert!(!panel.moved("https://site.example/"));
    assert!(read(&mut panel, "https://site.example/", "Home"));
    assert_eq!(panel.title(), "Mine");
    assert!(panel.moved("https://site.example/post/2"));
    assert!(panel.visit() > visit);
    panel.set_title("Mine");
    let visit = panel.visit();
    read(&mut panel, "https://site.example/post/3", "Another");
    assert_eq!(panel.title(), "Another");
    assert!(panel.visit() > visit);
}

#[test]
fn a_player_going_has_the_page_read_again() {
    let mut panel = panel();
    let (both, none) = (
        PageTold {
            found: true,
            read: true,
        },
        PageTold::default(),
    );
    assert_eq!(load(&mut panel, "a", "image/jpeg", 300_000), both);
    assert_eq!(load(&mut panel, "page.js", "text/javascript", 10), none);
    let playlist = "application/vnd.apple.mpegurl";
    load(&mut panel, "main.m3u8", playlist, 700);
    let part = load(&mut panel, "1.ts", "video/mp2t", 700_000);
    assert_eq!((part.found, part.read), (false, true));
    // Anything can be posted.
    for other in [
        json!("touch"),
        json!({"url": "https://cdn.example/2.ts"}),
        json!(null),
    ] {
        assert_eq!(panel.told(&other.to_string()), none);
    }
}

#[test]
fn the_adds_say_where_they_stand() {
    let mut panel = panel();
    load(&mut panel, "a.jpg", "image/jpeg", 300_000);
    let url = "https://cdn.example/a.jpg".to_owned();
    (panel.capture.uploads).insert(url, "1".to_owned());
    (panel.page_adds).insert(PAGE.to_owned(), "2".to_owned());
    panel.adds = ["1", "2", "3", "4"].map(str::to_owned).into();

    let going = [
        upload("1", UploadStatus::Downloading),
        upload("2", UploadStatus::Downloading),
        upload("other", UploadStatus::Failed("no".into())),
    ];
    let view = panel.view(&going);
    let mark = view.sections[0].files[0].mark.clone().expect("a mark");
    assert_eq!((mark.label.as_str(), mark.done), ("Adding…", false));
    assert_eq!(page(&view).label, "Downloading · 42%");
    assert!(page(&view).going && page(&view).mark.is_none());
    assert_eq!(view.summary.as_deref(), Some("Adding 2"));
    assert!(view.to_see.is_empty(), "not made here");

    let ended = [
        upload("1", UploadStatus::Duplicate("m".into())),
        upload("2", UploadStatus::Failed("no".into())),
        upload("3", UploadStatus::ChooseFile),
        upload("4", UploadStatus::Added),
    ];
    let view = panel.view(&ended);
    let mark = view.sections[0].files[0].mark.clone().expect("a mark");
    assert_eq!((mark.label.as_str(), mark.done), ("In Library", true));
    assert_eq!(page(&view).label, "Add This Page");
    assert_eq!(page(&view).mark, Some(AddStand::Failed.into()));
    assert_eq!(
        view.summary.as_deref(),
        Some("1 added · 1 already in the library · 1 with a file to choose · 1 not added")
    );
    let to_see: Vec<&str> = view.to_see.iter().map(|u| u.id.as_str()).collect();
    assert_eq!(to_see, ["3", "2"]);

    // Each page has its own.
    panel.opened("https://site.example/post/2");
    assert_eq!(page(&panel.view(&ended)).mark, None);
}

#[test]
fn a_press_offers_what_is_under_it() {
    let mut panel = panel();
    panel.opened("https://other.example/list");
    let (link, image) = ("https://site.example/post", "https://site.example/a.jpg");
    let labels = |panel: &PagePanel, link: Option<&str>, media: Option<(FoundKind, &str)>| {
        let media = media.map(|(kind, url)| (kind, url.to_owned()));
        let offers = panel.offers("Photos", link.map(str::to_owned), media);
        offers.into_iter().map(|o| o.label).collect::<Vec<_>>()
    };
    let on_image = Some((FoundKind::Image, image));
    assert_eq!(
        labels(&panel, Some(link), on_image),
        ["Add Image to “Photos”", "Add Link to “Photos”"]
    );
    // A player's own address and a script's link are nothing to download.
    let player = Some((FoundKind::Video, "blob:https://site.example/1"));
    assert_eq!(
        labels(&panel, Some("javascript:void(0)"), player),
        ["Add Page to “Photos”"]
    );

    // A plugin reads the site: its links say so, and its pages are always offered.
    panel.set_plugins(vec![plugin("Site Reader")]);
    assert_eq!(
        labels(&panel, Some(link), None),
        ["Add Link to “Photos” with Site Reader"]
    );
    assert_eq!(page(&panel.view(&[])).label, "Add This Page");
    panel.opened(link);
    assert_eq!(
        labels(&panel, None, on_image),
        [
            "Add Image to “Photos”",
            "Add Page to “Photos” with Site Reader"
        ]
    );
    let add = page(&panel.view(&[])).clone();
    assert_eq!(
        (add.label.as_str(), add.reads),
        ("Add with Site Reader", true)
    );
    panel.set_plugins(vec![plugin("A"), plugin("B")]);
    assert_eq!(page(&panel.view(&[])).label, "Add with 2 Plugins");
}

#[cfg(feature = "http")]
#[test]
fn an_encrypted_library_gets_files_only() {
    let mut panel = panel();
    panel.set_fetch("cache".into());
    panel.set_plugins(vec![plugin("Site Reader")]);
    for name in ["a.jpg", "b.jpg"] {
        load(&mut panel, name, "image/jpeg", 300_000);
    }
    load(&mut panel, "main.m3u8", "application/vnd.apple.mpegurl", 7);
    panel.pick_all(FoundKind::Image, true);
    let view = panel.view(&[]);
    assert_eq!((view.page, view.count), (None, 2), "no page, no playlist");
    assert_eq!(view.show_small, "Show Small Files");
    assert_eq!(view.add_picked.as_deref(), Some("Add 2"));
    assert!(!view.album_of_picked);

    let link = Some("https://site.example/post/2".to_owned());
    let image = Some((FoundKind::Image, "https://site.example/a.jpg".to_owned()));
    let offers = panel.offers("Photos", link.clone(), image);
    let labels: Vec<&str> = offers.iter().map(|offer| offer.label.as_str()).collect();
    assert_eq!(labels, ["Add Image to “Photos”"]);
    assert!(panel.offers("Photos", link, None).is_empty());
    // Only a server makes the file of a playlist, whatever the page shows it with.
    for (kind, name) in [(FoundKind::Stream, "main"), (FoundKind::Video, "a.m3u8")] {
        let video = Some((kind, format!("https://cdn.example/{name}")));
        assert!(panel.offers("Photos", None, video).is_empty(), "{name}");
    }
}
