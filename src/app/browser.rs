//! What the web browser of an app opens, the same in every app: what its address field
//! means ([`url_for`]), what a page may open a window for ([`is_sign_in`]), and where a
//! link that asks for one goes ([`links_script`]). Its tabs are in [`tabs`].

pub mod tabs;

use std::sync::LazyLock;

use regress::Regex;
use url::Url;

/// The page opened when the browser opens, as in the gallery app.
pub const START_PAGE: &str = "https://www.google.com";

/// The URL `text` from the address field opens; `None` when it is empty.
pub fn url_for(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(text.to_owned());
    }
    if text.contains(char::is_whitespace) || !text.contains('.') {
        return Some(format!(
            "https://www.google.com/search?q={}",
            encode_component(text)
        ));
    }
    Some(format!("https://{text}"))
}

/// `text` encoded as JavaScript's `encodeURIComponent` does: everything but letters,
/// digits and `-_.!~*'()` as `%XX` bytes of its UTF-8.
fn encode_component(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        let kept = byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte);
        if kept {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The only windows a page may open: those of the big accounts' sign-ins ("Continue with
/// Google"). The page is told in its window who signed in (`window.opener`), so it can be
/// neither a tab nor the page itself. Every other one a script asks for is an ad, most
/// often, and is refused; so is one that no click of the user's asked for.
///
/// A JavaScript regular expression on the whole address, for a web view that must answer at
/// once ([`is_sign_in`] elsewhere): sites signing in whatever they open, those that are more
/// than that with how the addresses of their sign-in start, and Firebase's page, which sends
/// to one of them.
pub const SIGN_INS: &str = concat!(
    r"^https:\/\/(?:",
    r"(?:accounts\.google\.com|appleid\.apple\.com|login\.live\.com|login\.microsoftonline\.com)\/",
    // With a version first: "/v19.0/dialog/oauth".
    r"|(?:(?:www|web|m)\.)?facebook\.com\/(?:v\d[\d.]*\/)?dialog\/oauth",
    r"|discord\.com\/oauth2\/",
    r"|github\.com\/login\/oauth\/",
    r"|(?:x|twitter)\.com\/i\/oauth2\/",
    r"|api\.(?:x|twitter)\.com\/oauth\/",
    r"|[a-z0-9.-]+\.(?:firebaseapp\.com|web\.app)\/__\/auth\/handler(?:[?#]|$)",
    r")",
);

/// Whether a page may open `url` in a window: a sign-in with an account of another site.
pub fn is_sign_in(url: &str) -> bool {
    static SIGN_IN: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(SIGN_INS).ok());
    // As a browser writes it: the host in lower case, no port of its own.
    let url = Url::parse(url).map(String::from);
    let found = |url: String| SIGN_IN.as_ref().is_some_and(|re| re.find(&url).is_some());
    url.is_ok_and(found)
}

/// A link the user clicks that would open a new window (`target="_blank"` or a name no
/// frame has, the page's `<base target>`, Ctrl, Shift or Cmd, the middle button) opens
/// in a new tab, or in the page where there are no tabs and from a frame (whose messages
/// the app does not get): new windows are all refused. Only real clicks (`isTrusted`): a
/// script clicking a link of its own opens nothing.
///
/// The page has the click first: it may do something else with it (`preventDefault`), or
/// say then where its link opens.
///
/// The app gets the tabs to open as a message with `key`, made for each page and known to
/// this script alone: a page could post one too, and open any number of them.
/// It runs before the page's own scripts, and keeps what it calls: they can replace it. It
/// is strict, for what it calls not to reach its functions (`caller`).
///
/// `key` is empty for a web view without tabs. Added at the start of every document, frames
/// included. It posts through WebView2's own messages, or WebKit's to a handler named `ipc`.
pub fn links_script(key: Option<&str>) -> String {
    include_str!("browser/links.js").replace("__TAB_KEY__", key.unwrap_or_default())
}

/// A link that asks for a tab of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TabLink {
    pub url: String,
    /// Shown at once, or opened behind the page.
    pub front: bool,
}

/// The tab asked by a message of the page, when it is of [`links_script`] with `key`.
pub fn tab_link(message: &str, key: &str) -> Option<TabLink> {
    let asked = (message.strip_prefix("tab:")?.strip_prefix(key)?).strip_prefix(':')?;
    let (place, url) = asked.split_once(':')?;
    let web = url.starts_with("https://") || url.starts_with("http://");
    (web && !key.is_empty()).then(|| TabLink {
        url: url.to_owned(),
        front: place == "front",
    })
}

#[cfg(test)]
mod tests {
    use super::{is_sign_in, links_script, tab_link, url_for};

    #[test]
    fn an_address_with_its_scheme_opens_as_typed() {
        assert_eq!(
            url_for("  https://example.com/a?b=c ").as_deref(),
            Some("https://example.com/a?b=c")
        );
        assert_eq!(
            url_for("HTTP://example.com").as_deref(),
            Some("HTTP://example.com")
        );
    }

    #[test]
    fn a_site_opens_with_https() {
        assert_eq!(
            url_for("example.com/photos").as_deref(),
            Some("https://example.com/photos")
        );
    }

    #[test]
    fn words_are_searched() {
        assert_eq!(
            url_for("red chairs").as_deref(),
            Some("https://www.google.com/search?q=red%20chairs")
        );
        assert_eq!(
            url_for("localhost").as_deref(),
            Some("https://www.google.com/search?q=localhost")
        );
        assert_eq!(
            url_for("café & co.").as_deref(),
            Some("https://www.google.com/search?q=caf%C3%A9%20%26%20co.")
        );
    }

    #[test]
    fn nothing_typed_opens_nothing() {
        assert_eq!(url_for("   "), None);
    }

    #[test]
    fn only_the_sign_ins_of_accounts_open_a_window() {
        for url in [
            "https://accounts.google.com/o/oauth2/auth?client_id=1&redirect_uri=storagerelay",
            "https://accounts.google.com/gsi/select?client_id=1",
            "https://appleid.apple.com/auth/authorize?client_id=1",
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            "https://www.facebook.com/dialog/oauth?client_id=1",
            "https://www.facebook.com/v19.0/dialog/oauth?client_id=1",
            "https://github.com/login/oauth/authorize?client_id=1",
            "https://discord.com/oauth2/authorize?client_id=1",
            "https://an-app.firebaseapp.com/__/auth/handler?apiKey=1",
            "https://an-app.web.app/__/auth/handler?apiKey=1",
            "https://m.facebook.com/v19.0/dialog/oauth?client_id=1",
            "https://facebook.com/dialog/oauth?client_id=1",
            "https://api.x.com/oauth/authenticate?oauth_token=1",
        ] {
            assert!(is_sign_in(url), "{url}");
        }
        for url in [
            "",
            "about:blank",
            "javascript:alert(1)",
            "http://accounts.google.com/o/oauth2/auth",
            "https://accounts.google.com.ads.example/o/oauth2/auth",
            "https://accounts.google.com@ads.example/",
            "https://accounts.google.com:8443/",
            "https://ads.example/?next=https://accounts.google.com/",
            "https://ads.example/dialog/oauth",
            "https://www.facebook.com/a-page",
            "https://www.facebook.com/video/dialog/oauth",
            "https://an-app.firebaseapp.com/offer",
            "https://an-app.web.app/",
            "https://ads.facebook.com/dialog/oauth",
            "https://an-app.firebaseapp.com/v1/__/auth/handler",
            "https://an-app.firebaseapp.com/v/__/auth/handler",
            "https://www.facebook.com/v/dialog/oauth",
            "https://github.com/v1/login/oauth/authorize",
            "https://ads.example/__/auth/handler",
        ] {
            assert!(!is_sign_in(url), "{url}");
        }
    }

    #[test]
    fn a_page_opens_a_tab_with_its_key_only() {
        assert!(links_script(Some("k1")).contains("'k1'"));
        assert!(!links_script(None).contains("__TAB_KEY__"));
        let link = tab_link("tab:k1:back:https://site.example/a:b", "k1").expect("a tab");
        assert_eq!(
            (link.url.as_str(), link.front),
            ("https://site.example/a:b", false)
        );
        for (message, key) in [
            ("tab:k2:front:https://site.example/", "k1"),
            ("tab::front:https://site.example/", ""),
            ("tab:k1:front:javascript:alert(1)", "k1"),
            ("touch", "k1"),
        ] {
            assert_eq!(tab_link(message, key), None, "{message}");
        }
    }
}
