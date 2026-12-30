use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::TcpListener;

use super::super::PageParsers;
use super::*;
use crate::app::sites::BrowserCookie;

#[test]
fn another_site_gets_nothing_meant_for_the_first() {
    let sent = |to: &str| {
        let headers = [
            ("User-Agent", "Browser"),
            ("x-token", "secret"),
            ("cookie", "session=1"),
            ("referer", "https://site.example/post?key=secret"),
        ];
        let headers = headers.map(|(name, value)| (name.to_owned(), value.to_owned()));
        let from = Url::parse("https://site.example/a.jpg").expect("an address");
        let to = Url::parse(to).expect("an address");
        let names = |(name, value): (String, String)| format!("{name}: {value}");
        let headers = redirected(headers.to_vec(), &from, &to);
        headers.into_iter().map(names).collect::<Vec<_>>()
    };
    assert_eq!(sent("https://site.example/b.jpg").len(), 4);
    assert_eq!(
        sent("https://cdn.example/b.jpg"),
        ["User-Agent: Browser", "referer: https://site.example/"]
    );
    // Nor where it was, once out of HTTPS.
    assert_eq!(sent("http://site.example/b.jpg"), ["User-Agent: Browser"]);
}

/// A site that has pictures as PNG only, and wants the page's cookie: its address.
fn png_site() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = listener.local_addr().expect("an address");
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut asked = [0; 4096];
            let read = stream.read(&mut asked).unwrap_or_default();
            let asked = String::from_utf8_lossy(&asked[..read]).into_owned();
            let status = match asked.split(' ').nth(1) {
                _ if !asked.contains("cookie: session=1") => "401 Unauthorized",
                Some(path) if path.ends_with(".png") => "200 OK",
                _ => "404 Not Found",
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: image/png\r\nContent-Length: 3\r\nConnection: close\r\n\r\npng"
            );
        }
    });
    format!("http://{address}")
}

#[tokio::test]
async fn an_album_s_links_are_those_its_site_has() {
    let site = png_site();
    let parsers = serde_json::json!([{"id": "p", "pattern": r"127\.0\.0\.1",
        "urlReplacements": [{"from": "/small/", "to": "/full/"}],
        "filesSelectors": [{"selector": ".gallery img"}]}]);
    let parsers = PageParsers::from_json(&parsers.to_string()).expect("a parser");
    let mut panel = PagePanel::new(parsers);
    let page = format!("{site}/post");
    panel.opened(&page);
    let small = [format!("{site}/small/1.jpg"), format!("{site}/small/2.jpg")];
    let answer = serde_json::json!({"url": page, "values": {"p": {"files": [small]}}});
    assert!(panel.read(&answer.to_string()));

    // Without the page's cookie, the site doesn't say.
    let mut browser = BrowserState::default();
    let asks = panel.unchecked(0, &HashSet::new(), &browser);
    let (_, ask) = asks.into_iter().next().expect("a picture");
    assert_eq!(read(ask).await, Err(Refusal::Unknown));

    browser.cookies = vec![BrowserCookie {
        name: "session".to_owned(),
        value: "1".to_owned(),
        domain: "127.0.0.1".to_owned(),
        path: "/".to_owned(),
        ..Default::default()
    }];
    let mut known = HashSet::new();
    loop {
        let asks = panel.unchecked(0, &known, &browser);
        if asks.is_empty() {
            break;
        }
        for (url, ask) in asks {
            if exists(ask).await == Err(Refusal::NoPicture) {
                assert!(panel.preview_failed(&url));
            }
            known.insert(url);
        }
    }
    let full = [format!("{site}/full/1.png"), format!("{site}/full/2.png")];
    let urls = full.to_vec();
    assert_eq!(panel.album(0), Some(Pick::Medias { urls, album: true }));
    assert_eq!(panel.album(1), None);
    let album = panel.capture().groups().remove(0);
    let ask = Ask::of_file(panel.capture(), &album[0], true, &browser).expect("a picture");
    assert_eq!(read(ask).await.as_deref(), Ok(&b"png"[..]));
}
