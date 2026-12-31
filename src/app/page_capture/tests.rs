use serde_json::json;

use super::*;

const PAGE: &str = "https://www.site.example/post/12#top";

fn capture() -> PageCapture {
    with_parsers(PageParsers::default())
}

fn with_parsers(parsers: PageParsers) -> PageCapture {
    let mut capture = PageCapture::new(parsers);
    capture.opened(PAGE);
    capture
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    (list.iter())
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn answer(url: &str, mime: &str, size: u64) -> PageResponse {
    PageResponse {
        url: url.to_owned(),
        status: 200,
        request_headers: Vec::new(),
        response_headers: pairs(&[
            ("Content-Type", mime),
            ("Content-Length", &size.to_string()),
        ]),
    }
}

fn urls(capture: &PageCapture) -> Vec<String> {
    capture.medias().into_iter().map(|m| m.url).collect()
}

fn pick(urls: &[&str], album: bool) -> Pick {
    Pick::Medias {
        urls: urls.iter().map(|url| url.to_string()).collect(),
        album,
    }
}

fn cookie(name: &str, domain: &str, path: &str, secure: bool) -> BrowserCookie {
    BrowserCookie {
        name: name.to_owned(),
        value: "1".to_owned(),
        domain: domain.to_owned(),
        path: path.to_owned(),
        secure,
        expires: None,
    }
}

#[test]
fn lists_images_videos_and_streams_only() {
    let kind = |url: &str, mime: &str| {
        let mut capture = capture();
        capture.heard(answer(url, mime, 200_000));
        capture.medias().first().map(|media| media.kind)
    };
    let (image, video, stream) = (
        Some(FoundKind::Image),
        Some(FoundKind::Video),
        Some(FoundKind::Stream),
    );
    let cdn = "https://cdn.example/";
    for (path, mime, expected) in [
        ("a", "image/webp", image),
        ("a", "Video/MP4; codecs=avc1", video),
        ("a", "application/x-mpegURL", stream),
        ("a", "audio/mpegurl", stream),
        ("a", "application/dash+xml", stream),
        // A playlist told by its address, whatever its type says.
        ("a.m3u8?t=1", "text/plain", stream),
        ("a.MP4", "application/octet-stream", video),
        ("a.jpg", "application/octet-stream", image),
        ("a.ts", "video/mp2t", video),
        // The page about a photo, a script, an icon.
        ("photo.jpg", "text/html", None),
        ("a.ts", "text/plain", None),
        ("a.mp4", "application/json", None),
        ("a.svg", "image/svg+xml", None),
        ("a", "image/x-icon", None),
        ("a", "application/octet-stream", None),
        ("a.m4s", "video/mp4", None),
    ] {
        assert_eq!(
            kind(&format!("{cdn}{path}"), mime),
            expected,
            "{path} {mime}"
        );
    }
    assert_eq!(kind("blob:https://site.example/1", "video/mp4"), None);
}

#[test]
fn a_player_s_file_without_a_type_is_a_video() {
    let mut capture = capture();
    let mut response = answer("https://cdn.example/file/9", "application/octet-stream", 10);
    response.status = 206;
    response.request_headers = pairs(&[("Sec-Fetch-Dest", "video")]);
    (response.response_headers).push(("Content-Range".into(), "bytes 0-9/5000000".into()));
    assert!(capture.heard(response));
    let media = &capture.medias()[0];
    assert_eq!(media.kind, FoundKind::Video);
    // The file's size, not the part's.
    assert_eq!(media.size, Some(5_000_000));
}

#[test]
fn refused_answers_are_not_listed() {
    let mut capture = capture();
    for (status, listed) in [(403, false), (302, false), (304, true)] {
        let mut response = answer("https://cdn.example/a.jpg", "image/jpeg", 9000);
        response.status = status;
        assert_eq!(capture.heard(response), listed, "{status}");
    }
}

#[test]
fn an_element_whose_file_failed_is_not_listed() {
    let mut capture = capture();
    let url = "https://cdn.example/private.mp4";
    let mut response = answer(url, "text/plain", 10);
    response.status = 403;
    assert!(!capture.heard(response));
    let shown = |width: u32| {
        json!({"url": PAGE, "medias": [{"url": url, "tag": "video", "width": width}]}).to_string()
    };
    // Its element still names it.
    assert!(capture.read(&shown(0)));
    assert!(!capture.message(&json!({"redseat": "media", "url": url}).to_string()));
    assert!(capture.medias().is_empty());
    // Loaded since: it is one.
    assert!(capture.read(&shown(640)));
    assert_eq!(urls(&capture), [url]);
    capture.clear();
    assert!(capture.heard(answer(url, "video/mp4", 900_000)));
    assert!(capture.read(&shown(0)));
    assert_eq!(urls(&capture), [url]);
}

#[test]
fn a_link_changed_to_another_site_carries_nothing_of_the_first() {
    let parsers = json!([{
        "id": "p1", "name": "Site", "pattern": r"site\.example",
        "urlReplacements": [{"from": "//small.example/", "to": "//full.example/"}],
    }]);
    let mut capture = with_parsers(PageParsers::from_json(&parsers.to_string()).unwrap());
    let browser = BrowserState {
        cookies: vec![
            cookie("small", "small.example", "/", true),
            cookie("full", "full.example", "/", true),
        ],
        user_agent: Some("Browser".into()),
    };
    let mut sent = |url: &str| {
        let mut response = answer(url, "image/jpeg", 9000);
        response.request_headers = pairs(&[
            ("Authorization", "Bearer x"),
            ("Referer", "https://small.example/frame?id=1"),
        ]);
        capture.heard(response);
        let picked = pick(&[url], false);
        let mut downloads = capture.downloads(&picked, &PageInfo::default(), &browser, false);
        downloads.remove(0).requests.remove(0)
    };
    let changed = sent("https://small.example/a.jpg");
    assert_eq!(changed.url, "https://full.example/a.jpg");
    assert_eq!(changed.headers, Some(pairs(&[("user-agent", "Browser")])));
    assert_eq!(changed.referer.as_deref(), Some("https://small.example/"));
    let cookies = changed.cookies.unwrap();
    assert_eq!(cookies.len(), 1);
    assert_eq!(cookies[0].name, "full");
    // The same site's keeps them.
    let kept = sent("https://other.example/a.jpg").headers.unwrap();
    assert!(kept.contains(&("authorization".into(), "Bearer x".into())));
}

/// A message of the page's script.
fn said(url: &str, more: serde_json::Value) -> String {
    let mut message = json!({"redseat": "media", "url": url});
    (message.as_object_mut().unwrap()).extend(more.as_object().unwrap().clone());
    message.to_string()
}

fn one_request(capture: &PageCapture, url: &str) -> Option<RsRequest> {
    let (info, browser) = (PageInfo::default(), BrowserState::default());
    let downloads = capture.downloads(&pick(&[url], false), &info, &browser, false);
    downloads.into_iter().next()?.requests.into_iter().next()
}

#[test]
fn a_page_names_the_site_of_a_frame_never_an_address() {
    let url = "https://cdn.example/a.mp4";
    for (document, referer) in [
        ("https://cdn.example/admin?secret=1", "https://cdn.example/"),
        ("https://player.example/embed/1", "https://player.example/"),
        ("about:srcdoc", "https://www.site.example/"),
        (PAGE, "https://www.site.example/"),
    ] {
        let mut capture = capture();
        assert!(capture.message(&said(url, json!({"document": document}))));
        let request = one_request(&capture, url).unwrap();
        assert_eq!(request.referer.as_deref(), Some(referer), "{document}");
    }
}

#[test]
fn what_is_no_media_is_not_listed_by_an_element_either() {
    let mut capture = capture();
    for (url, mime) in [
        ("https://cdn.example/a.jpg", "text/html; charset=utf-8"),
        ("https://cdn.example/a.mp4", "application/json"),
        ("https://cdn.example/app.ts", "application/javascript"),
        ("https://cdn.example/logo", "image/svg+xml"),
    ] {
        assert!(!capture.heard(answer(url, mime, 9000)), "{url}");
        // Its timing entry, then its element.
        assert!(!capture.message(&said(url, json!({}))), "{url}");
        let shown = json!({"tag": "image", "width": 500, "height": 500});
        assert!(!capture.message(&said(url, shown)), "{url}");
    }
    // Any other answer is not kept: an API's.
    capture.heard(answer("https://site.example/api", "application/json", 10));
    assert_eq!(capture.refused.len(), 4);
}

#[test]
fn an_answer_s_length_is_the_file_s_only_when_it_is_whole() {
    let size = |status: u16| {
        let mut capture = capture();
        let mut response = answer("https://cdn.example/a.jpg", "image/jpeg", 0);
        response.status = status;
        capture.heard(response).then(|| capture.medias()[0].size)
    };
    assert_eq!(size(200), Some(Some(0)));
    // Not sent again, or several parts.
    assert_eq!(size(304), Some(None));
    assert_eq!(size(206), Some(None));
    // Nothing at all.
    assert_eq!(size(204), None);
}

#[test]
fn a_video_known_as_a_playlist_later_is_a_stream() {
    let mut capture = capture();
    let live = "https://cdn.example/live";
    let part = answer("https://cdn.example/1.ts", "video/mp2t", 900_000);
    assert!(capture.heard(part));
    assert!(capture.message(&said(live, json!({"tag": "video", "width": 640}))));
    assert!(capture.heard(answer(live, "application/vnd.apple.mpegurl", 90)));
    assert_eq!(urls(&capture), [live]);
    let media = &capture.medias()[0];
    assert_eq!((media.kind, media.width), (FoundKind::Stream, Some(640)));
    assert!(one_request(&capture, live).unwrap().manifest.is_some());
}

#[test]
fn the_web_view_s_referer_wins_over_the_page_s() {
    let mut capture = capture();
    let url = "https://cdn.example/a.jpg";
    capture.message(&said(url, json!({"document": "https://player.example/1"})));
    let mut response = answer(url, "image/jpeg", 9000);
    response.request_headers = pairs(&[("Referer", "https://frame.example/")]);
    capture.heard(response);
    let referer = one_request(&capture, url).unwrap().referer;
    assert_eq!(referer.as_deref(), Some("https://frame.example/"));
}

#[test]
fn a_file_asked_without_a_referer_is_added_without_one() {
    let url = "https://cdn.example/a.jpg";
    let referer = |headers: &[(&str, &str)]| {
        let mut capture = capture();
        // The page's script may have told of it first.
        capture.message(&said(url, json!({"document": PAGE})));
        let mut response = answer(url, "image/jpeg", 9000);
        response.request_headers = pairs(headers);
        capture.heard(response);
        one_request(&capture, url).unwrap().referer
    };
    assert_eq!(referer(&[("Accept", "image/*")]), None);
    // No header told at all: not known.
    let site = Some("https://www.site.example/".to_owned());
    assert_eq!(referer(&[]), site);
}

#[test]
fn a_link_changed_into_something_else_is_not_sent() {
    let parsers = json!([{
        "id": "p1", "name": "Site", "pattern": r"site\.example",
        "urlReplacements": [{"from": "https://bad.example", "to": "file://"}],
    }]);
    let mut capture = with_parsers(PageParsers::from_json(&parsers.to_string()).unwrap());
    let bad = "https://bad.example/etc/a.jpg";
    capture.heard(answer(bad, "image/jpeg", 9000));
    assert_eq!(one_request(&capture, bad), None);
}

#[test]
fn an_album_is_named_by_the_page() {
    let mut capture = capture();
    let url = "https://cdn.example/a.jpg";
    capture.heard(answer(url, "image/jpeg", 9000));
    let info = PageInfo {
        title: Some("The page".into()),
        ..Default::default()
    };
    let name = |album: bool| {
        let browser = BrowserState::default();
        let downloads = capture.downloads(&pick(&[url], album), &info, &browser, false);
        downloads[0].group_filename.clone()
    };
    assert_eq!(name(true).as_deref(), Some("The page"));
    assert_eq!(name(false), None);
}

#[test]
fn a_page_read_again_keeps_the_format_an_image_shows_in() {
    let mut capture = with_parsers(PageParsers::from_json(&exported()).unwrap());
    let found = json!({"files": [["https://cdn.example/small/a.jpg"]]});
    assert!(read(&mut capture, found.clone()));
    assert!(capture.preview_failed("https://cdn.example/full/a.jpg"));
    let png = "https://cdn.example/full/a.png";
    assert!(read(&mut capture, found));
    assert_eq!(capture.groups()[0][0].url, png);
    // Another file: from its own format.
    let other = json!({"files": [["https://cdn.example/small/b.jpg"]]});
    assert!(read(&mut capture, other));
    assert_eq!(capture.groups()[0][0].url, "https://cdn.example/full/b.jpg");
}

#[test]
fn a_page_s_values_are_whole_links_and_plain_texts() {
    let parsers = json!([{
        "id": "p1", "name": "Site", "pattern": r"site\.example",
        "urlReplacements": [{"from": "www.site.example/small", "to": "cdn.example/full"}],
        "thumb": {"selector": "img", "property": "src"},
        "filesSelectors": [{"selector": ".gallery img"}],
        "tags": [{"selector": ".tag"}, {"selector": "a", "beforeSpaceOnly": true}],
    }]);
    let mut capture = with_parsers(PageParsers::from_json(&parsers.to_string()).unwrap());
    assert!(read(
        &mut capture,
        json!({
            "thumb": [["/small/t.jpg"]],
            "files": [["/small/1.jpg"]],
            "tags": [["<span>blue</span>", "1 &lt; 2"], ["\n  red sky\n"]],
        })
    ));
    let info = capture.info();
    assert_eq!(info.tags, ["blue", "1 < 2", "red"]);
    let full = |name: &str| format!("https://cdn.example/full/{name}.jpg");
    assert_eq!(info.thumbnail, Some(full("t")));
    assert_eq!(capture.groups()[0][0].url, full("1"));
}

#[test]
fn a_cookie_goes_where_a_browser_sends_it() {
    let sent = |url: &str, name: &str, domain: &str, path: &str| {
        !cookies_of(url, &[cookie(name, domain, path, true)]).is_empty()
    };
    let file = "https://cdn.site.example/full/a.jpg";
    assert!(sent(file, "a", "site.example", "/"));
    assert!(sent(file, "a", "cdn.site.example", "/full"));
    assert!(sent(file, "a", ".site.example", "/full/"));
    // Of its host alone, by its name.
    assert!(!sent(file, "__Host-a", "site.example", "/"));
    assert!(sent(file, "__Host-a", "cdn.site.example", "/"));
    assert!(!sent(
        "https://site.example/full",
        "a",
        "site.example",
        "/full/"
    ));
    assert!(!sent(
        "https://site.example/fuller",
        "a",
        "site.example",
        "/full"
    ));
    // An address has no subdomain.
    assert!(!sent("https://1.2.3.4/a.jpg", "a", "3.4", "/"));
    assert!(sent("https://1.2.3.4/a.jpg", "a", "1.2.3.4", "/"));
}

#[test]
fn a_stream_hides_its_parts() {
    let mut capture = capture();
    let part = |at: u8| {
        answer(
            &format!("https://cdn.example/{at}.ts"),
            "video/mp2t",
            500_000,
        )
    };
    assert!(capture.heard(part(1)));
    let list = "https://cdn.example/list.m3u8";
    assert!(capture.heard(answer(list, "application/vnd.apple.mpegurl", 900)));
    assert!(!capture.heard(part(2)));
    assert_eq!(urls(&capture), [list]);
}

#[test]
fn a_file_loaded_in_parts_is_listed_whole() {
    let mut capture = capture();
    let url = "https://cdn.example/v.mp4?sig=a%2Fb%3D&bytestart=0&byteend=99";
    capture.heard(answer(url, "video/mp4", 100));
    capture.heard(answer(
        "https://cdn.example/v.mp4?sig=a%2Fb%3D&bytestart=100&byteend=199",
        "video/mp4",
        100,
    ));
    let medias = capture.medias();
    assert_eq!(medias.len(), 1);
    // The signature is left as written.
    assert_eq!(medias[0].url, "https://cdn.example/v.mp4?sig=a%2Fb%3D");
    assert_eq!(medias[0].size, None);
}

#[test]
fn another_page_forgets_the_files_and_an_address_changed_in_place_does_not() {
    let mut capture = capture();
    capture.heard(answer("https://cdn.example/a.jpg", "image/jpeg", 9000));
    capture.moved("https://www.site.example/post/13");
    assert_eq!(capture.medias().len(), 1);
    capture.opened("https://www.site.example/post/14");
    assert!(capture.medias().is_empty());
}

#[test]
fn the_oldest_files_go_past_the_most_kept() {
    let mut capture = capture();
    for at in 0..MEDIAS_KEPT + 2 {
        capture.heard(answer(
            &format!("https://cdn.example/{at}.jpg"),
            "image/jpeg",
            9000,
        ));
    }
    let urls = urls(&capture);
    assert_eq!(urls.len(), MEDIAS_KEPT);
    assert_eq!(urls[0], "https://cdn.example/2.jpg");
}

#[test]
fn decoration_is_small() {
    let mut capture = capture();
    capture.heard(answer("https://cdn.example/icon.png", "image/png", 900));
    capture.heard(answer("https://cdn.example/photo.jpg", "image/jpeg", 9000));
    capture.heard(answer("https://cdn.example/empty.mp4", "video/mp4", 9000));
    let mut told = |name: &str, side: u32| {
        let url = format!("https://cdn.example/{name}.jpg");
        capture.message(
            &json!({"redseat": "media", "url": url, "tag": "image", "width": side, "height": 10})
                .to_string(),
        )
    };
    assert!(told("avatar", 48));
    assert!(told("banner", 900));
    let small: Vec<bool> = (capture.medias().iter())
        .map(FoundMedia::is_small)
        .collect();
    assert_eq!(small, [true, false, true, true, false]);
}

#[test]
fn a_page_s_messages_name_files_and_nothing_else() {
    let mut capture = capture();
    let frame = "https://player.example/embed/1?autoplay=1";
    assert!(
        capture.message(
            &json!({
                "redseat": "media", "url": "https://cdn.example/live", "status": 200,
                "type": "application/vnd.apple.mpegurl", "document": frame,
                // Not its to say.
                "headers": [["authorization", "x"]], "referer": "https://bank.example/",
            })
            .to_string()
        )
    );
    for text in [
        "touch",
        "{}",
        r#"{"redseat":"other","url":"https://cdn.example/a.jpg"}"#,
        r#"{"redseat":"media","url":"javascript:alert(1)","tag":"image"}"#,
        r#"{"redseat":"media","url":7}"#,
    ] {
        assert!(!capture.message(text), "{text}");
    }
    let downloads = capture.downloads(
        &pick(&["https://cdn.example/live"], false),
        &PageInfo::default(),
        &BrowserState::default(),
        false,
    );
    let request = &downloads[0].requests[0];
    assert_eq!(request.headers, None);
    // The frame that loaded it, as a browser tells another site.
    assert_eq!(request.referer.as_deref(), Some("https://player.example/"));
    assert_eq!(
        request.manifest.as_ref().map(|manifest| manifest.kind),
        Some(RsManifestKind::Hls)
    );
}

#[test]
fn a_file_is_asked_as_the_browser_loaded_it() {
    let mut capture = capture();
    let url = "https://img.site.example/full/a.jpg";
    let mut response = answer(url, "image/jpeg", 9000);
    response.request_headers = pairs(&[
        ("User-Agent", "Browser/1"),
        ("Referer", "https://www.site.example/post/12"),
        ("X-Key", "k"),
        ("Range", "bytes=0-"),
        ("Accept-Encoding", "br"),
        ("Cookie", "a=1"),
        ("If-None-Match", "x"),
        (":authority", "img.site.example"),
    ]);
    capture.heard(response);
    let browser = BrowserState {
        cookies: vec![
            cookie("site", ".site.example", "/", true),
            cookie("host", "img.site.example", "/full", false),
            cookie("other-path", "img.site.example", "/fu", false),
            cookie("other-host", "www.site.example", "/", false),
            cookie("other-site", "badsite.example", "/", false),
            cookie("parent", "example.site.example", "/", false),
        ],
        user_agent: Some("Browser/2".into()),
    };
    let info = PageInfo {
        title: Some("A post".into()),
        people: vec!["Alice".into()],
        season: Some(2),
        thumbnail: Some("/t.jpg".into()),
        ..Default::default()
    };
    let downloads = capture.downloads(&pick(&[url], false), &info, &browser, true);
    assert_eq!(downloads.len(), 1);
    assert!(!downloads[0].group);
    let request = &downloads[0].requests[0];
    assert_eq!(request.url, url);
    assert_eq!(
        request.headers,
        Some(pairs(&[("user-agent", "Browser/1"), ("x-key", "k")]))
    );
    assert_eq!(
        request.referer.as_deref(),
        Some("https://www.site.example/post/12")
    );
    let names = |request: &RsRequest| -> Vec<String> {
        let cookies = request.cookies.iter().flatten();
        cookies.map(|cookie| cookie.name.clone()).collect()
    };
    assert_eq!(names(request), ["site", "host"]);
    assert!(request.ignore_origin_duplicate);
    assert_eq!(request.origin_url.as_deref(), Some(PAGE));
    assert_eq!(request.title.as_deref(), Some("A post"));
    assert_eq!(request.people_lookup, Some(vec!["Alice".to_owned()]));
    assert_eq!(request.tags_lookup, None);
    assert_eq!(request.season, Some(2));
    let thumbnail = request.thumbnail.as_ref().unwrap();
    assert_eq!(thumbnail.url, "https://www.site.example/t.jpg");
    assert_eq!(names(thumbnail), ["site", "other-host"]);
    assert_eq!(
        thumbnail.headers,
        Some(pairs(&[("user-agent", "Browser/2")]))
    );
}

#[test]
fn an_album_is_one_download_and_files_apart_are_each_theirs() {
    let mut capture = capture();
    let (a, b) = ("https://cdn.example/a.jpg", "https://cdn.example/b.jpg");
    for url in [a, b] {
        capture.heard(answer(url, "image/jpeg", 9000));
    }
    let count = |urls: &[&str], album: bool| -> Vec<usize> {
        let (info, browser) = (PageInfo::default(), BrowserState::default());
        (capture.downloads(&pick(urls, album), &info, &browser, false))
            .iter()
            .map(|download| {
                assert_eq!(download.group, album);
                download.requests.len()
            })
            .collect()
    };
    assert_eq!(count(&[a, b], true), [2]);
    assert_eq!(count(&[a, b], false), [1, 1]);
    assert_eq!(count(&[], true), [0; 0]);
    assert_eq!(count(&["file:///c:/secret.jpg"], false), [0; 0]);
}

#[test]
fn a_page_and_its_links_are_sent_as_they_are() {
    let capture = capture();
    let sent = |pick: Pick| {
        let (info, browser) = (PageInfo::default(), BrowserState::default());
        let downloads = capture.downloads(&pick, &info, &browser, false);
        (downloads.first()).map(|download| {
            let request = &download.requests[0];
            (request.url.clone(), request.referer.clone())
        })
    };
    assert_eq!(sent(Pick::Page), Some((PAGE.into(), Some(PAGE.into()))));
    let link = |url: &str| Pick::Link { url: url.into() };
    assert_eq!(
        sent(link("/post/9")),
        Some((
            "https://www.site.example/post/9".into(),
            Some("https://www.site.example/post/12".into())
        ))
    );
    assert_eq!(
        sent(link("https://host.example/f/1")).unwrap().1.as_deref(),
        Some("https://www.site.example/")
    );
    assert_eq!(sent(link("magnet:?xt=1")), None);
}

// --- Page parsers

/// A file as the extension exports it.
fn exported() -> String {
    json!([{
        "id": "p1",
        "name": "Site",
        "pattern": r"site\.example\/post\/\d+",
        "urlReplacements": [
            {"from": "/small/", "to": "/full/"},
            {"from": r"(?<=_)(\d+)x(\d+)\.", "to": "$2-$1$$.", "useRegex": true},
        ],
        "cleanText": [" (official)"],
        "description": [{"selector": "h1"}, {"selector": ".text", "method": "selector"}],
        "thumb": {"selector": "img.cover", "property": "src"},
        "season": {"selector": ".season"},
        "person": [{"selector": ".author", "rootOnly": true, "replaces": [["by ", ""]]}],
        "fixedPeople": ["Bob"],
        "tags": [{"selector": ".tag", "beforeSpaceOnly": true}, {"selector": "a", "regex": "#(\\w+)"}],
        "fixedTags": [],
        "filesSelectors": [{"selector": ".gallery img"}],
        "series": null,
    }])
    .to_string()
}

fn read(capture: &mut PageCapture, values: serde_json::Value) -> bool {
    capture.read(&json!({"url": PAGE, "title": " The page ", "values": {"p1": values}}).to_string())
}

#[test]
fn a_page_is_read_by_the_user_s_parsers() {
    let mut capture = with_parsers(PageParsers::from_json(&exported()).unwrap());
    let script = capture.read_script();
    assert!(
        script.contains(r#""selector":".gallery img","method":null,"property":"src","all":true"#)
    );
    assert!(script.contains(r#""selector":"h1","method":null,"property":"innerText","all":false"#));
    assert!(read(
        &mut capture,
        json!({
            "description": [["A title (official)"], ["Some text"]],
            "thumb": [["https://cdn.example/small/c_10x20.jpg"]],
            "season": [["2 of 5"]],
            "person": [["by Tom &amp; Ann (official)<span>x</span>", "Bob"]],
            "tags": [["blue sky", ""], ["see #red now", "plain"]],
            "files": [["https://cdn.example/small/1_10x20.jpg", "/small/2.jpg", "data:image/png,x"]],
        })
    ));
    assert_eq!(
        *capture.info(),
        PageInfo {
            title: Some("The page".into()),
            description: Some("A title\nSome text".into()),
            people: vec!["Tom & Ann".into(), "Bob".into()],
            tags: vec!["blue".into(), "red".into(), "plain".into()],
            series: vec![],
            season: Some(2),
            episode: None,
            thumbnail: Some("https://cdn.example/full/c_20-10$.jpg".into()),
        }
    );
    let groups = capture.groups();
    assert_eq!(groups.len(), 1);
    let files: Vec<&str> = groups[0].iter().map(|media| media.file.as_str()).collect();
    assert_eq!(
        files,
        [
            "https://cdn.example/full/1_20-10$.jpg",
            "https://www.site.example/full/2.jpg"
        ]
    );
}

#[test]
fn a_parser_being_written_is_tried_on_the_open_page() {
    let mut own = PageParsers::from_json(&exported()).unwrap().own()[0].clone();
    // It reads another site for now, and one of its selectors isn't one.
    own.pattern = r"other\.example".into();
    let mut capture = capture();
    let files = capture.medias().len();
    let script = capture.try_script(&own);
    assert!(script.contains(r#""selector":".gallery img""#), "{script}");

    let answer = |values: serde_json::Value| {
        json!({"url": PAGE, "title": "x", "values": {"p1": values}}).to_string()
    };
    let values = json!({
        "description": [["A title (official)"], null],
        "season": [["2 of 5"]],
        "person": [["by Tom &amp; Ann (official)<span>x</span>"]],
        "tags": [["blue sky", "blue sea"], []],
        "files": [["/small/2.jpg", "data:image/png,x"]],
    });
    let tried = capture.tried(&own, &answer(values.clone())).unwrap();
    assert!(!tried.reads_page);
    let of = |field| -> Vec<SelectorTried> {
        let found = tried.found.iter().find(|(of, _)| *of == field);
        found.unwrap().1.clone()
    };
    let found = |values: &[&str]| {
        SelectorTried::Found(values.iter().map(|value| (*value).to_owned()).collect())
    };
    assert_eq!(
        of(ParserField::Description),
        [found(&["A title"]), SelectorTried::Unreadable]
    );
    assert_eq!(of(ParserField::Season), [found(&["2"])]);
    assert_eq!(of(ParserField::Person), [found(&["Tom & Ann"])]);
    assert_eq!(of(ParserField::Tags), [found(&["blue"]), found(&[])]);
    assert_eq!(
        of(ParserField::Files),
        [found(&["https://www.site.example/full/2.jpg"])]
    );
    assert!(of(ParserField::Series).is_empty());

    own.pattern = r"site\.example".into();
    let tried = capture.tried(&own, &answer(values)).unwrap();
    assert!(tried.reads_page);
    // Nothing of the page changed, and another page's answer is left.
    assert_eq!((capture.medias().len(), capture.groups().len()), (files, 0));
    assert!(capture.info().tags.is_empty());
    capture.opened("https://other.example/");
    assert_eq!(capture.tried(&own, &answer(json!({}))), None);
}

#[test]
fn the_parsers_are_searched_imported_and_named_for_export() {
    let parser = |id: &str, name: &str, pattern: &str| PageParser {
        id: id.into(),
        name: Some(name.into()),
        pattern: pattern.into(),
        ..Default::default()
    };
    let mut parsers = PageParsers::new(vec![
        parser("a", "A Site", r"^https?://www\.site\.example/"),
        parser("b", "Another", "other"),
    ]);
    for typed in [" a site ", "SITE.example", r"site\.ex"] {
        let ids: Vec<_> = parsers.search(typed).iter().map(|p| &p.id).collect();
        assert_eq!(ids, ["a"], "{typed}");
    }
    assert_eq!(parsers.search(" ").len(), 2);
    assert!(parsers.search("none").is_empty());

    let file = r#"[{"id": "b", "name": "Newer", "pattern": "b"}, {"id": "c", "pattern": "c"}]"#;
    let (imported, said) = PageParsers::from_export(file).unwrap();
    assert_eq!(said, "2 page parsers imported.");
    parsers.merge(&imported);
    assert_eq!(parsers.own().len(), 3);
    assert_eq!(parsers.get("b").unwrap().label(), "Newer");
    assert!(PageParsers::from_export("[]").is_err());
    assert!(PageParsers::from_export("a page").is_err());

    // Kept by the app, one it can't use doesn't hide the others.
    let kept = r#"[{"id": "a", "pattern": "("}, {"id": "b", "pattern": "site"}]"#;
    assert!(PageParsers::from_export(kept).is_err());
    assert_eq!(PageParsers::from_kept(kept).unwrap().own().len(), 2);

    assert_eq!(export_name(None), "page-parsers.json");
    assert_eq!(export_name(Some("A site: 1/2")), "parser-A-site--1-2.json");
}

#[test]
fn a_new_parser_reads_the_site_it_is_made_on() {
    let parser = PageParser::of_site("n".into(), "https://www.site.example/post/1");
    assert_eq!(parser.label(), "site.example");
    assert_eq!(parser.problem(), None);
    let mut parsers = PageParsers::new(vec![parser.clone()]);
    let mut reads = |page: &str| {
        parsers.put(PageParser {
            url_replacements: vec![UrlReplacement {
                from: "a".into(),
                to: "b".into(),
                ..Default::default()
            }],
            ..parser.clone()
        });
        parsers.replace_url(page, "a") == "b"
    };
    assert!(reads("https://www.site.example/post/2"));
    assert!(reads("https://site.example/"));
    assert!(reads("http://m.site.example:8080/x"));
    assert!(!reads("https://othersite.example/"));
    assert!(!reads("https://other.example/?https://site.example/"));

    let address = "http://[::1]:8080/post";
    let mut local = PageParser::of_site("l".into(), address);
    local.fixed_tags = vec!["here".into()];
    let mut capture = PageCapture::new(PageParsers::new(vec![local.clone()]));
    capture.opened(address);
    let answer = json!({"url": address, "values": {"l": {}}}).to_string();
    assert!(capture.tried(&local, &answer).expect("tried").reads_page);

    // Alone in its file, as the extension exports one.
    let mut others = PageParsers::default();
    assert_eq!(others.import(&parser.to_json()), Ok(1));
    assert_eq!(others.own(), [parser]);
}

#[test]
fn what_a_parser_says_that_we_do_not_know_is_kept() {
    let written = json!([{
        "id": "a", "pattern": "a", "newer": {"x": 1},
        "urlReplacements": [{"from": "a", "to": "b", "useRegex": false, "newer": 2}],
        "tags": [{"selector": ".t", "newer": [3]}],
    }]);
    let parsers = PageParsers::from_json(&written.to_string()).unwrap();
    let again: serde_json::Value = serde_json::from_str(&parsers.to_json()).unwrap();
    assert_eq!(again, written);
}

#[test]
fn a_description_tried_is_cleaned_as_the_one_kept() {
    let line = |selector: &str| Selector {
        selector: selector.into(),
        ..Default::default()
    };
    let parser = PageParser {
        id: "d".into(),
        pattern: r"site\.example".into(),
        clean_text: vec![" (official)".into()],
        description: vec![line(".a"), line(".b")],
        ..Default::default()
    };
    let mut capture = PageCapture::new(PageParsers::new(vec![parser.clone()]));
    capture.opened(PAGE);
    let values = json!({"d": {"description": [["A (official)"], ["B (official)"]]}});
    let answer = json!({"url": PAGE, "title": "x", "values": values}).to_string();
    let tried = capture.tried(&parser, &answer).unwrap();
    let (_, found) = (tried.found.into_iter())
        .find(|(field, _)| *field == ParserField::Description)
        .unwrap();
    let lines: Vec<String> = (found.into_iter())
        .flat_map(|found| match found {
            SelectorTried::Found(values) => values,
            SelectorTried::Unreadable => vec![],
        })
        .collect();
    assert!(capture.read(&answer));
    assert_eq!(lines, ["A", "B (official)"]);
    assert_eq!(capture.info().description, Some(lines.join("\n")));
}

#[test]
fn a_parser_without_an_address_reads_no_page() {
    let parser = PageParser {
        id: "a".into(),
        ..Default::default()
    };
    let answer = json!({"url": PAGE, "values": {}}).to_string();
    assert!(!capture().tried(&parser, &answer).unwrap().reads_page);
}

#[test]
fn a_field_is_edited_by_its_list() {
    let mut parser = PageParser::default();
    for field in ParserField::ALL {
        let selectors = ["a", "b"].map(|selector| Selector {
            selector: selector.into(),
            ..Default::default()
        });
        field.set_selectors(&mut parser, selectors.to_vec());
        let kept = if field.single() { 1 } else { 2 };
        assert_eq!(field.selectors(&parser), &selectors[..kept]);
        field.set_fixed(&mut parser, vec!["one".into()]);
    }
    let fixed: Vec<_> = (ParserField::ALL.into_iter())
        .filter(|field| field.fixed(&parser).is_some_and(|names| names == ["one"]))
        .collect();
    assert_eq!(
        fixed,
        [ParserField::Series, ParserField::Person, ParserField::Tags]
    );
}

#[test]
fn an_album_s_full_picture_is_asked_as_the_small_one_was() {
    let mut capture = with_parsers(PageParsers::from_json(&exported()).unwrap());
    let small = "https://cdn.example/small/a.jpg";
    let full = "https://cdn.example/full/a.jpg";
    let mut response = answer(small, "image/jpeg", 900);
    response.request_headers = pairs(&[
        ("Authorization", "Bearer x"),
        ("Referer", "https://player.example/"),
    ]);
    capture.heard(response);
    assert!(read(&mut capture, json!({"files": [[small]]})));
    // Its size is the small one's: not told as the full one's.
    let group = &capture.groups()[0];
    assert_eq!((group[0].url.as_str(), group[0].size), (full, None));
    let downloads = capture.downloads(
        &pick(&[full], true),
        &PageInfo::default(),
        &BrowserState::default(),
        false,
    );
    let request = &downloads[0].requests[0];
    assert_eq!(request.url, full);
    assert_eq!(request.referer.as_deref(), Some("https://player.example/"));
    let headers = Some(pairs(&[("authorization", "Bearer x")]));
    assert_eq!(request.headers, headers);
}

#[test]
fn a_text_without_its_children_is_read_from_its_markup() {
    let parsers = json!([{
        "id": "p1", "name": "Site", "pattern": r"site\.example",
        "description": [{"selector": "h1", "rootOnly": true}],
    }]);
    let mut capture = with_parsers(PageParsers::from_json(&parsers.to_string()).unwrap());
    let script = capture.read_script();
    assert!(script.contains(r#""selector":"h1","method":null,"property":"innerHTML""#));
    let found = json!({"description": [["Tom &amp; Ann<span>Buy now</span>"]]});
    assert!(read(&mut capture, found));
    assert_eq!(capture.info().description.as_deref(), Some("Tom & Ann"));
}

#[test]
fn a_file_loaded_small_is_added_full() {
    let mut capture = with_parsers(PageParsers::from_json(&exported()).unwrap());
    let small = "https://cdn.example/small/a.jpg";
    capture.heard(answer(small, "image/jpeg", 9000));
    let media = &capture.medias()[0];
    assert_eq!(media.url, small);
    assert_eq!(media.file, "https://cdn.example/full/a.jpg");
    let (info, browser) = (PageInfo::default(), BrowserState::default());
    let downloads = capture.downloads(&pick(&[small], false), &info, &browser, false);
    assert_eq!(downloads[0].requests[0].url, media.file);
    // On another page, its parsers don't.
    capture.moved("https://www.site.example/about");
    assert_eq!(capture.medias()[0].file, small);
}

#[test]
fn an_album_s_image_is_tried_in_the_other_formats() {
    let mut capture = with_parsers(PageParsers::from_json(&exported()).unwrap());
    read(
        &mut capture,
        json!({"files": [["https://cdn.example/a.jpg/1.jpg?v=.jpg"]]}),
    );
    let url = |capture: &PageCapture| capture.groups()[0][0].url.clone();
    for format in ["png", "webp"] {
        assert!(capture.preview_failed(&url(&capture)));
        assert_eq!(
            url(&capture),
            format!("https://cdn.example/a.jpg/1.{format}?v=.jpg")
        );
    }
    assert!(!capture.preview_failed(&url(&capture)));
    let (info, browser) = (PageInfo::default(), BrowserState::default());
    let shown = url(&capture);
    let downloads = capture.downloads(&pick(&[&shown], true), &info, &browser, false);
    assert_eq!(downloads[0].requests[0].url, shown);
}

#[test]
fn what_a_page_shows_completes_what_it_loaded() {
    let mut capture = capture();
    let photo = "https://cdn.example/a.jpg";
    capture.heard(answer(photo, "image/jpeg", 9000));
    let page = json!({"url": PAGE, "title": "", "medias": [
        {"url": photo, "tag": "image", "width": 800, "height": 600},
        {"url": "https://cdn.example/v", "tag": "video", "width": 0, "height": 0,
         "poster": "https://cdn.example/p.jpg"},
    ]});
    // As a web view answers it: JSON, or a JSON text holding it.
    assert!(capture.read(&json!(page.to_string()).to_string()));
    let medias = capture.medias();
    assert_eq!(medias.len(), 2);
    assert_eq!((medias[0].size, medias[0].width), (Some(9000), Some(800)));
    assert_eq!((medias[1].kind, medias[1].width), (FoundKind::Video, None));
    assert_eq!(
        medias[1].poster.as_deref(),
        Some("https://cdn.example/p.jpg")
    );
    assert_eq!(capture.info().title, None);
}

#[test]
fn files_are_listed_by_their_place_on_the_page_or_their_size() {
    let mut capture = capture();
    let url = |name: &str| format!("https://cdn.example/{name}");
    let loaded = [
        ("unseen.jpg", "image/jpeg", 700),
        ("small.jpg", "image/jpeg", 900),
        ("large.jpg", "image/jpeg", 500),
        ("clip.mp4", "video/mp4", 800),
        ("live.m3u8", "application/vnd.apple.mpegurl", 100),
    ];
    for (name, mime, size) in loaded {
        capture.heard(answer(&url(name), mime, size));
    }
    let read = |capture: &mut PageCapture, shown: &[(&str, &str, u32)]| {
        let medias: Vec<_> = (shown.iter())
            .map(|(name, tag, shown)| {
                json!({"url": url(name), "tag": tag, "width": 9, "height": 9, "shown": shown})
            })
            .collect();
        assert!(capture.read(&json!({"url": PAGE, "medias": medias}).to_string()));
    };
    let names = |capture: &PageCapture, order| -> Vec<String> {
        let medias = capture.medias_by(order).into_iter();
        medias.map(|media| media.name).collect()
    };
    // The large one shows small too, after.
    let shown = [
        ("small.jpg", "image", 100),
        ("large.jpg", "image", 9000),
        ("large.jpg", "image", 50),
        ("clip.mp4", "video", 400),
    ];
    read(&mut capture, &shown);
    assert_eq!(
        names(&capture, FoundOrder::Shown),
        [
            "large.jpg",
            "clip.mp4",
            "small.jpg",
            "unseen.jpg",
            "live.m3u8"
        ]
    );
    assert_eq!(
        names(&capture, FoundOrder::Size),
        [
            "small.jpg",
            "clip.mp4",
            "unseen.jpg",
            "large.jpg",
            "live.m3u8"
        ]
    );
    assert_eq!(capture.medias()[0].name, "unseen.jpg", "as loaded");

    // Read again: the large one closed, the small one opened.
    read(
        &mut capture,
        &[("small.jpg", "image", 9000), ("clip.mp4", "video", 0)],
    );
    assert_eq!(
        names(&capture, FoundOrder::Shown),
        [
            "small.jpg",
            "clip.mp4",
            "unseen.jpg",
            "large.jpg",
            "live.m3u8"
        ]
    );
}

/// The main playlist of a video, its others beside it.
const MAIN: &str = "#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Audio\",URI=\"/video/1234567890/sound.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,CODECS=\"avc1,mp4a\"
low.m3u8

#EXT-X-STREAM-INF:BANDWIDTH=2500000,CODECS=\"avc1,mp4a\",RESOLUTION=1280x720
https://cdn.example/video/1234567890/high.m3u8?t=1
";

#[test]
fn a_video_s_playlists_are_listed_as_its_main_one() {
    let base = "https://cdn.example/video/1234567890";
    let hls = "application/x-mpegURL";
    let main = answer(&format!("{base}/main.m3u8"), hls, 500);
    assert!(main.is_playlist() && !main.is_part());
    assert!(answer(&format!("{base}/1.m4s"), "video/mp4", 500).is_part());

    let mut capture = capture();
    // Heard before the main one's text is read, or after.
    capture.heard(answer(&format!("{base}/low.m3u8"), hls, 500));
    capture.heard(main.clone());
    assert_eq!(capture.medias().len(), 2);
    assert!(capture.playlist(&main.url, MAIN));
    assert!(!capture.playlist(&main.url, MAIN), "known");
    for other in ["high.m3u8?t=1", "sound.m3u8"] {
        assert!(!capture.heard(answer(&format!("{base}/{other}"), hls, 500)));
    }
    let parts = "#EXTM3U\n#EXTINF:3.0,\n1.m4s\n";
    assert!(!capture.playlist(&format!("{base}/low.m3u8"), parts));
    let medias = capture.medias();
    assert_eq!(medias.len(), 1);
    assert_eq!(medias[0].name, "main.m3u8");
    assert_eq!((medias[0].width, medias[0].height), (Some(1280), Some(720)));

    // An element plays one of the others: the main one plays.
    let low = json!({"url": format!("{base}/low.m3u8"), "tag": "video", "shown": 900,
        "playing": true, "poster": "https://cdn.example/p.jpg"});
    assert!(capture.read(&json!({"url": PAGE, "medias": [low]}).to_string()));
    let medias = capture.medias();
    assert_eq!((medias.len(), medias[0].shown), (1, Some(900)));
    assert!(medias[0].playing && medias[0].poster.is_some());

    // Told by the page itself.
    let mut capture = self::capture();
    let told = |name: &str, text: &str| {
        let url = format!("{base}/{name}");
        json!({"redseat": "media", "url": url, "status": 200, "type": hls, "playlist": text})
            .to_string()
    };
    assert!(capture.message(&told("main.m3u8", MAIN)));
    assert!(!capture.message(&told("low.m3u8", parts)));
    assert_eq!(capture.medias().len(), 1);
}

#[test]
fn a_stream_shows_as_its_player_does() {
    let mut capture = capture();
    let hls = "application/x-mpegURL";
    let stream = |id: &str| format!("https://cdn.example/video/{id}/pl/main.m3u8");
    let ids = ["1111111111", "2222222222", "3333333333"];
    for id in ids {
        capture.heard(answer(&stream(id), hls, 500));
    }
    let player = |id: &str, shown: u32, playing: bool| {
        let poster = format!("https://img.example/video_thumb/{id}/img/a.jpg");
        json!({"url": "", "tag": "video", "poster": poster, "shown": shown, "playing": playing})
    };
    let read = |capture: &mut PageCapture, players: Vec<serde_json::Value>| {
        assert!(capture.read(&json!({"url": PAGE, "players": players}).to_string()));
        let medias = capture.medias_by(FoundOrder::Shown).into_iter();
        medias
            .map(|media| (media.url, media.playing, media.poster.is_some()))
            .collect::<Vec<_>>()
    };
    // The one playing, though smaller; the one loaded ahead last.
    let players = vec![player(ids[1], 900, false), player(ids[2], 500, true)];
    let shown = read(&mut capture, players);
    let expected = [
        (stream(ids[2]), true, true),
        (stream(ids[1]), false, true),
        (stream(ids[0]), false, false),
    ];
    assert_eq!(shown, expected);
    // Another one plays; one hidden is no one's.
    let players = vec![player(ids[1], 900, true), player(ids[0], 0, true)];
    let shown = read(&mut capture, players);
    assert_eq!(shown[0], (stream(ids[1]), true, true));
    assert!(shown[1..].iter().all(|(_, playing, _)| !playing));

    // Without a common id, a player is known only when alone with a stream.
    let bare = json!({"url": "", "tag": "video", "shown": 500, "playing": true});
    assert!(
        read(&mut capture, vec![bare.clone()])
            .iter()
            .all(|(_, playing, _)| !playing)
    );
    let mut capture = self::capture();
    capture.heard(answer(&stream(ids[0]), hls, 500));
    assert!(read(&mut capture, vec![bare.clone()])[0].1);
    // Another one that an element of its own shows is not left.
    capture.heard(answer(&stream(ids[1]), hls, 500));
    let own = json!({"url": stream(ids[1]), "tag": "video", "shown": 400});
    let page = json!({"url": PAGE, "medias": [own], "players": [bare]});
    assert!(capture.read(&page.to_string()));
    let playing: Vec<_> = capture.medias().iter().map(|media| media.playing).collect();
    assert_eq!(playing, [true, false]);
}

#[test]
fn an_answer_of_another_site_s_page_is_left() {
    let mut capture = capture();
    for text in [
        "null",
        "",
        "[]",
        r#"{"url":"https://other.example/","title":"x"}"#,
        r#"{"url":"","title":"x"}"#,
    ] {
        assert!(!capture.read(text), "{text}");
    }
    assert_eq!(*capture.info(), PageInfo::default());
    // The same site's, whose address changed in place.
    assert!(capture.read(r#"{"url":"https://www.site.example/post/13","title":"x"}"#));
    assert_eq!(capture.url(), "https://www.site.example/post/13");
}

#[test]
fn parsers_are_kept_and_exchanged_as_the_extension_s_files() {
    let mut parsers = PageParsers::from_json(&exported()).unwrap();
    assert_eq!(PageParsers::from_json(&parsers.to_json()).unwrap(), parsers);
    // One alone, the same: replaced.
    let one = r#"{"id": "p1", "name": "New", "pattern": "x"}"#;
    assert_eq!(parsers.import(one), Ok(1));
    assert_eq!(parsers.own().len(), 1);
    assert_eq!(parsers.own()[0].label(), "New");
    // Nothing added from a file with a wrong one.
    for wrong in [
        "nothing",
        "3",
        r#"[{"id": "p2", "pattern": "x"}, {"id": "p3", "pattern": "("}]"#,
        r#"{"name": "no id"}"#,
    ] {
        assert!(parsers.import(wrong).is_err(), "{wrong}");
    }
    assert_eq!(parsers.own().len(), 1);
    parsers.remove("p1");
    assert_eq!(parsers, PageParsers::default());
    assert_eq!(parsers.to_json(), "[]");
}

#[test]
fn our_parsers_read_the_pages_they_are_for() {
    let asked = |parsers: &PageParsers, url: &str| -> Vec<String> {
        let asked: Vec<serde_json::Value> = serde_json::from_str(&parsers.asked(url)).unwrap();
        (asked.iter())
            .map(|parser| parser["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let ours = PageParsers::default();
    let post = "https://x.com/someone/status/1/photo/1";
    assert_eq!(asked(&ours, post), ["twitter-status"]);
    assert_eq!(
        asked(&ours, "https://www.instagram.com/p/abc/"),
        ["instagram-post"]
    );
    for other in ["https://netflix.com/a/status/1", "https://x.com/someone"] {
        assert!(asked(&ours, other).is_empty(), "{other}");
    }
    // The user's of the same id is read instead.
    let own = PageParser {
        id: "twitter-status".into(),
        pattern: "nowhere".into(),
        ..Default::default()
    };
    assert!(asked(&PageParsers::new(vec![own]), post).is_empty());
}

#[test]
fn the_watching_script_posts_as_the_web_view_takes_it() {
    let script = watch_script("window.ipc.postMessage");
    assert!(script.contains("window.ipc.postMessage(text)"));
    assert!(!script.contains("__POST__"));
}

#[test]
fn the_plugins_reading_the_page_are_those_of_its_site() {
    let plugin = |id: &str, domains: &[&str]| PagePlugin {
        id: id.into(),
        name: id.into(),
        domains: domains.iter().map(|domain| domain.to_string()).collect(),
    };
    let plugins = [
        plugin("site", &["other.example", "Site.example"]),
        plugin("novels", &["site.example/novel"]),
        plugin("alike", &["notsite.example", "example.site"]),
    ];
    let of = |url: &str| -> Vec<String> {
        let mut capture = PageCapture::default();
        capture.opened(url);
        let plugins = capture.plugins(&plugins);
        plugins.into_iter().map(|plugin| plugin.id).collect()
    };
    assert_eq!(of(PAGE), ["site"]);
    assert_eq!(of("https://site.example/?id=12"), ["site"]);
    assert_eq!(of("https://m.site.example/novel/3"), ["site", "novels"]);
    assert_eq!(of("https://site.example/novels/3"), ["site"]);
    // A front page is no post.
    assert!(of("https://www.site.example/#top").is_empty());
    assert!(of("https://unknown.example/post").is_empty());
    assert!(of("about:blank").is_empty());
}
