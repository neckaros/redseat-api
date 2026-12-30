//! The small pictures of what an app's browser found in a page. The page's own copies stay
//! in its web view: the app asks its sites for them again, with the headers and cookies
//! the page's requests had.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, HeaderName, HeaderValue, LOCATION};
use reqwest::redirect::Policy;
use reqwest::{StatusCode, Url};
use tokio::sync::Semaphore;

use super::panel::PagePanel;
use super::{BrowserState, FoundKind, FoundMedia, PageCapture, PageInfo, Pick};

/// How many are asked at once.
const TOGETHER: usize = 6;
/// A bigger picture is not read for its small one.
const MAX_BYTES: usize = 25 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

/// The request of a picture, as the page would make it.
#[derive(Clone, PartialEq)]
pub struct Ask {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

impl Ask {
    /// The request of `pick`, one file or link of the page.
    pub fn of(capture: &PageCapture, pick: &Pick, browser: &BrowserState) -> Option<Ask> {
        let downloads = capture.downloads(pick, &PageInfo::default(), browser, false);
        let request = downloads.into_iter().next()?.requests.into_iter().next()?;
        let mut headers = request.headers.unwrap_or_default();
        headers.extend((request.referer).map(|referer| ("referer".to_owned(), referer)));
        let cookies: Vec<String> = (request.cookies.iter().flatten())
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect();
        if !cookies.is_empty() {
            headers.push(("cookie".to_owned(), cookies.join("; ")));
        }
        Some(Ask {
            url: request.url,
            headers,
        })
    }

    /// The request of a file's picture. One of an album is its own (its link may be
    /// guessed: [`PageCapture::preview_failed`] when the site has none), another picture's
    /// the one the page shows, a video's its poster.
    pub fn of_file(
        capture: &PageCapture,
        file: &FoundMedia,
        album: bool,
        browser: &BrowserState,
    ) -> Option<Ask> {
        let url = picture_of(file)?.to_owned();
        let own = file.kind == FoundKind::Image && (album || file.file == file.url);
        let pick = match own {
            true => Pick::Medias {
                urls: vec![url],
                album: false,
            },
            false => Pick::Link { url },
        };
        Ask::of(capture, &pick, browser)
    }
}

/// The link of a file's picture, which names it: none for a video without a poster.
pub fn picture_of(file: &FoundMedia) -> Option<&str> {
    match file.kind {
        FoundKind::Image => Some(&file.url),
        FoundKind::Video | FoundKind::Stream => file.poster.as_deref(),
    }
}

impl PagePanel {
    /// The pictures of the album `at` whose links are to check before it is added, but
    /// those `known` to be there: they may be guessed from their small ones'. Each that is
    /// [`refused`] goes to [`PagePanel::preview_failed`], then the links are looked at
    /// again.
    pub fn unchecked(
        &self,
        at: usize,
        known: &HashSet<String>,
        browser: &BrowserState,
    ) -> Vec<(String, Ask)> {
        let files = self.capture().groups().into_iter().nth(at);
        (files.into_iter().flatten())
            .filter(|file| !known.contains(&file.url))
            .filter_map(|file| {
                let ask = Ask::of_file(self.capture(), &file, true, browser)?;
                Some((file.url, ask))
            })
            .collect()
    }
}

/// Which of the pictures asked for their site doesn't have, by their name in `asks`.
pub async fn refused(asks: Vec<(String, Ask)>) -> Vec<String> {
    let answers = asks.into_iter().map(async |(url, ask)| {
        let refused = exists(ask).await == Err(Refusal::NoPicture);
        refused.then_some(url)
    });
    let answers = futures_util::future::join_all(answers).await;
    answers.into_iter().flatten().collect()
}

/// Why there is no picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The site has none there: another format may be the one.
    NoPicture,
    /// It could not say: too slow, too many requests, an error of its own.
    Unknown,
}

/// The picture of `ask`, as its site gives it.
pub async fn read(ask: Ask) -> Result<Vec<u8>, Refusal> {
    let _turn = TURNS.acquire().await.map_err(|_| Refusal::Unknown)?;
    let mut response = answer(client(), ask).await?;
    let mut bytes = Vec::new();
    while let Some(part) = (response.chunk().await).map_err(|_| Refusal::Unknown)? {
        if bytes.len() + part.len() > MAX_BYTES {
            return Err(Refusal::Unknown);
        }
        bytes.extend_from_slice(&part);
    }
    Ok(bytes)
}

/// Whether the site has the picture of `ask`, its content left unread.
pub async fn exists(ask: Ask) -> Result<(), Refusal> {
    let _turn = TURNS.acquire().await.map_err(|_| Refusal::Unknown)?;
    answer(client(), ask).await.map(|_| ())
}

static TURNS: Semaphore = Semaphore::const_new(TOGETHER);

/// How many times a site may send elsewhere.
const REDIRECTS: usize = 5;

fn client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    let client = CLIENT.get_or_init(|| {
        let client = reqwest::Client::builder().timeout(TIMEOUT);
        without_redirects(client).build().ok()
    });
    client.as_ref()
}

/// A client for [`answer`], which follows the redirects itself.
pub(crate) fn without_redirects(client: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    client.redirect(Policy::none())
}

/// The answer to `ask`, once it is a file's. What was meant for a site is not sent to
/// another it redirects to.
pub(crate) async fn answer(
    client: Option<&reqwest::Client>,
    ask: Ask,
) -> Result<reqwest::Response, Refusal> {
    let client = client.ok_or(Refusal::Unknown)?;
    let mut url = Url::parse(&ask.url).map_err(|_| Refusal::Unknown)?;
    let mut headers = ask.headers;
    let mut left = REDIRECTS;
    let response = loop {
        let mut request = client.get(url.clone());
        for (name, value) in &headers {
            // One that cannot be sent is left out.
            if let (Ok(name), Ok(value)) =
                (HeaderName::try_from(name), HeaderValue::try_from(value))
            {
                request = request.header(name, value);
            }
        }
        let response = request.send().await.map_err(|_| Refusal::Unknown)?;
        let next = (response.headers().get(LOCATION))
            .filter(|_| response.status().is_redirection())
            .and_then(|next| url.join(next.to_str().ok()?).ok());
        let Some(next) = next else {
            break response;
        };
        left = left.checked_sub(1).ok_or(Refusal::Unknown)?;
        headers = redirected(headers, &url, &next);
        url = next;
    };
    let status = response.status();
    // Refused for want of a sign-in, or for asking too much: the picture may be there.
    let unsaid = [StatusCode::UNAUTHORIZED, StatusCode::TOO_MANY_REQUESTS];
    if status.is_client_error() && !unsaid.contains(&status) {
        return Err(Refusal::NoPicture);
    }
    if !status.is_success() {
        return Err(Refusal::Unknown);
    }
    let kind = response.headers().get(CONTENT_TYPE);
    let kind = kind.and_then(|kind| kind.to_str().ok()).unwrap_or_default();
    // A site's "not found" page is no picture; a file served without its type may be.
    if kind.starts_with("text/") {
        return Err(Refusal::NoPicture);
    }
    Ok(response)
}

/// The headers of a request sent from `from` to `to`: another site gets what any would,
/// and of the referer its site only, as from a browser.
fn redirected(headers: Vec<(String, String)>, from: &Url, to: &Url) -> Vec<(String, String)> {
    if from.origin() == to.origin() {
        return headers;
    }
    (headers.into_iter())
        .filter_map(|(name, value)| match name.to_ascii_lowercase().as_str() {
            "user-agent" | "accept" | "accept-language" => Some((name, value)),
            "referer" => {
                let referer = Url::parse(&value).ok()?;
                (referer.scheme() == to.scheme() || to.scheme() == "https")
                    .then(|| (name, format!("{}/", referer.origin().ascii_serialization())))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests;
