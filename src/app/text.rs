//! What the screens say, in English: durations, sizes, initials, the sync's progress
//! and the cloud's errors.

use crate::error::{Error, ErrorKind};
#[cfg(feature = "mirror")]
use crate::mirror::{LibrarySyncState, MirrorStatus, SyncKind};

/// A video's duration as its badge shows it: `m:ss`, or `h:mm:ss` past an hour.
pub fn duration(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A movie's or an episode's length from its minutes: "2h 5m", "45m", "2h".
pub fn runtime(minutes: u64) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

/// A day from Unix milliseconds, in UTC: "Mar 3, 2021". Release and air dates are
/// days, kept at midnight UTC.
pub fn day(millis: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    match time::OffsetDateTime::from_unix_timestamp(millis.div_euclid(1000)) {
        Ok(date) => {
            let month = MONTHS.get(usize::from(u8::from(date.month())) - 1);
            format!("{} {}, {}", month.unwrap_or(&""), date.day(), date.year())
        }
        Err(_) => String::new(),
    }
}

/// When something comes out, by calendar day (the TV app's `formatWhen`): "Today" (or
/// earlier), "Tomorrow", "In 3 days" within a week, then "Oct 12", "Jan 5, 2027" in
/// another year. `at` is a release or air date, a day kept at midnight UTC and read in
/// UTC like [`day`]; today is `now`'s day where the user is, `utc_offset` seconds east
/// of UTC (0 for UTC; with feature `local-time`, `filter::local_utc_offset`).
pub fn when(at: i64, now: i64, utc_offset: i32) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let date = |millis: i64| {
        time::OffsetDateTime::from_unix_timestamp(millis.div_euclid(1000)).map(|d| d.date())
    };
    let today = now.saturating_add(i64::from(utc_offset) * 1000);
    let (Ok(release), Ok(today)) = (date(at), date(today)) else {
        return String::new();
    };
    match (release - today).whole_days() {
        ..=0 => "Today".to_owned(),
        1 => "Tomorrow".to_owned(),
        days @ 2..=7 => format!("In {days} days"),
        _ => {
            let month = MONTHS.get(usize::from(u8::from(release.month())) - 1);
            let month = month.unwrap_or(&"");
            match release.year() == today.year() {
                true => format!("{month} {}", release.day()),
                false => format!("{month} {}, {}", release.day(), release.year()),
            }
        }
    }
}

/// A description in paragraphs: its lines trimmed and joined, a blank line between
/// paragraphs, quotes around all of it taken off.
pub fn paragraphs(text: &str) -> Vec<String> {
    let text = text.trim();
    let quoted = (text.strip_prefix('"').and_then(|t| t.strip_suffix('"')))
        .filter(|inner| !inner.contains('"'));
    let text = quoted.unwrap_or(text);
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            if !current.is_empty() {
                paragraphs.push(current.join(" "));
                current.clear();
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current.join(" "));
    }
    paragraphs
}

/// How long before `now` `millis` was (both Unix milliseconds): "just now",
/// "5 minutes ago", "3 hours ago", "2 days ago", then the day: "Mar 3, 2021".
pub fn ago(millis: i64, now: i64) -> String {
    let seconds = now.saturating_sub(millis).max(0) / 1000;
    let count = |n: i64, unit: &str| match n {
        1 => format!("1 {unit} ago"),
        n => format!("{n} {unit}s ago"),
    };
    match seconds {
        0..60 => "just now".to_owned(),
        60..3_600 => count(seconds / 60, "minute"),
        3_600..86_400 => count(seconds / 3_600, "hour"),
        86_400..604_800 => count(seconds / 86_400, "day"),
        _ => day(millis),
    }
}

/// A count with thousands separators: "12,345".
pub fn thousands(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Bytes in KB, MB, GB or TB (1024-based, as Windows shows them): "3.3 MB", "5 GB".
pub fn bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1024.;
    let mut unit = 0;
    while value >= 1024. && unit < UNITS.len() - 1 {
        value /= 1024.;
        unit += 1;
    }
    if value < 10. {
        format!("{} {}", decimals(value, 1), UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// A bit rate in bits per second, 1000-based as rates go: "12.4 Mb/s", "850 kb/s".
pub fn bitrate(bits_per_second: u64) -> String {
    const UNITS: [&str; 3] = ["kb/s", "Mb/s", "Gb/s"];
    if bits_per_second < 1000 {
        return format!("{bits_per_second} b/s");
    }
    let mut value = bits_per_second as f64 / 1000.;
    let mut unit = 0;
    while value >= 1000. && unit < UNITS.len() - 1 {
        value /= 1000.;
        unit += 1;
    }
    if value < 100. {
        format!("{} {}", decimals(value, 1), UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// A number with at most `places` decimals, without trailing zeros: 29.97, 25, 1.8.
pub fn decimals(value: f64, places: usize) -> String {
    let text = format!("{value:.places$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// A video codec's name as players show it: "H.264", "HEVC", "AV1"; else upper case.
pub fn video_codec(codec: &str) -> String {
    match crate::library::video_codec(codec) {
        Some((name, _)) => (*name).to_owned(),
        None => codec.trim().to_uppercase(),
    }
}

/// A photo's exposure: "26 mm · ƒ/1.8 · 1/120 s · ISO 100", the parts it has. A shutter
/// speed gets " s" unless it ends with one.
pub fn exposure(
    focal: Option<u64>,
    f_number: Option<f64>,
    shutter: Option<&str>,
    iso: Option<u64>,
) -> Option<String> {
    let shutter = shutter.map(str::trim).filter(|s| !s.is_empty()).map(|s| {
        if s.ends_with('s') {
            s.to_owned()
        } else {
            format!("{s} s")
        }
    });
    let parts: Vec<String> = [
        focal.filter(|f| *f > 0).map(|f| format!("{f} mm")),
        (f_number.filter(|f| *f > 0.)).map(|f| format!("ƒ/{}", decimals(f, 1))),
        shutter,
        iso.filter(|i| *i > 0).map(|i| format!("ISO {i}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// An avatar's initials: the first letter of the first two words of `name`, upper case.
pub fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

/// What a kind of item is called in the sync's progress.
#[cfg(feature = "mirror")]
fn kind_name(kind: SyncKind) -> &'static str {
    match kind {
        SyncKind::Deleted => "deletions",
        kind => kind.name(),
    }
}

/// What the sync of a library is doing, for a progress panel, with its progress in
/// percent when the server gave a total.
#[cfg(feature = "mirror")]
pub fn sync_progress(sync: Option<&LibrarySyncState>) -> (String, Option<f64>) {
    match sync {
        Some(LibrarySyncState::Syncing(progress)) => {
            let what = kind_name(progress.kind);
            match progress.total {
                Some(total) if total > 0 => (
                    format!("Syncing {what}: {} of {total}", progress.fetched),
                    Some((progress.fetched as f64 / total as f64 * 100.).min(100.)),
                ),
                _ if progress.fetched > 0 => {
                    (format!("Syncing {what}: {}", progress.fetched), None)
                }
                _ => (format!("Syncing {what}…"), None),
            }
        }
        Some(LibrarySyncState::Queued) => ("Waiting for the other libraries…".to_owned(), None),
        // The sync ended; the medias are being read.
        _ => ("Almost there…".to_owned(), None),
    }
}

/// What the sync of the library on screen, or of the others, is doing, in a few words
/// for a status bar. `None` when nothing syncs.
#[cfg(feature = "mirror")]
pub fn sync_summary(status: &MirrorStatus, library: Option<&str>) -> Option<String> {
    if let Some(LibrarySyncState::Syncing(progress)) =
        library.and_then(|id| status.libraries.get(id))
    {
        let what = kind_name(progress.kind);
        return Some(match progress.total {
            Some(total) if total > 0 => format!("Syncing {what}: {} of {total}", progress.fetched),
            _ if progress.fetched > 0 => format!("Syncing {what}: {}", progress.fetched),
            _ => format!("Syncing {what}…"),
        });
    }
    match status.busy() {
        0 => None,
        1 => Some("Syncing 1 library…".to_owned()),
        n => Some(format!("Syncing {n} libraries…")),
    }
}

/// A cloud error worded for the screen.
pub fn cloud_error(error: &Error) -> String {
    match error.kind() {
        ErrorKind::Network | ErrorKind::Timeout => {
            format!("Cannot reach the Redseat cloud. Check your connection. ({error})")
        }
        ErrorKind::Unauthorized | ErrorKind::Forbidden => {
            format!("The Redseat cloud refused this Google account. ({error})")
        }
        _ => error.to_string(),
    }
}

/// The pinned tabs of the browser could not be changed (`failed`, "Couldn’t pin the tab").
pub fn pinned_tab_error(failed: &str, error: &Error) -> String {
    match error.kind() {
        ErrorKind::NotFound => format!("{failed}: The Redseat cloud doesn’t keep tabs yet."),
        ErrorKind::Unauthorized => format!("{failed}: {SESSION_EXPIRED}"),
        _ => format!("{failed}: {}", cloud_error(error)),
    }
}

/// The user's page parsers could not be read or changed.
pub fn page_parsers_error(error: &Error) -> String {
    match error.kind() {
        ErrorKind::NotFound => "The Redseat cloud doesn’t keep page parsers yet.".to_owned(),
        ErrorKind::Unauthorized => SESSION_EXPIRED.to_owned(),
        _ => cloud_error(error),
    }
}

/// A tab of the browser with neither a title nor an address.
pub const NEW_TAB: &str = "New Tab";

/// Said when the cloud no longer knows the saved session.
pub const SESSION_EXPIRED: &str = "Your session expired. Sign in again.";

/// Why the Google sign-in cannot start in a desktop build without a Google client.
pub const GOOGLE_NOT_CONFIGURED: &str = "This build has no Google sign-in client: it was \
     built without the JSON file of a Google OAuth client of type \"Desktop app\" \
     (REDSEAT_GOOGLE_CLIENT_FILE).";

/// Why the Google sign-in cannot start: the Google client built in does not read.
pub fn google_client_invalid(error: &dyn std::fmt::Display) -> String {
    format!("The Google client embedded in this build is invalid: {error}")
}

/// The Google step of a sign-in (the browser, the code's exchange) failed.
pub fn google_error(error: &Error) -> String {
    format!("The Google sign-in failed. ({error})")
}

/// The saved session token could not be read from the credential store.
pub fn session_unreadable(error: &str) -> String {
    format!("The saved session could not be read ({error}).")
}

/// The saved session could not be checked with the cloud, and there is no user known
/// to start offline with.
pub fn restore_failed(error: &Error) -> String {
    match error.kind() {
        ErrorKind::Network | ErrorKind::Timeout => cloud_error(error),
        _ => format!("The Redseat cloud could not check your session. ({error})"),
    }
}

/// The cloud did not list the user's servers.
pub fn servers_failed(error: &Error) -> String {
    format!("Cannot list your servers: {error}")
}

/// Signed in, but the credential store did not keep the session token.
pub fn session_not_kept(error: &str) -> String {
    format!("The session is not kept for the next start ({error}).")
}

/// Signed out, but the credential store still holds the session token.
pub fn session_not_forgotten(error: &str) -> String {
    format!("The saved session could not be forgotten ({error}).")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "mirror")]
    use crate::mirror::{ConnectionState, SyncProgress};

    #[test]
    fn a_session_ended_is_not_a_google_account_refused() {
        let error = Error::Unauthorized {
            message: SESSION_EXPIRED.to_owned(),
            status: None,
            path: None,
        };
        assert_eq!(page_parsers_error(&error), SESSION_EXPIRED);
        let tab = pinned_tab_error("Couldn’t pin the tab", &error);
        assert_eq!(
            tab,
            "Couldn’t pin the tab: Your session expired. Sign in again."
        );
    }

    #[test]
    fn times_ago_read_in_the_largest_unit() {
        let now = 1_700_000_000_000;
        assert_eq!(ago(now - 20_000, now), "just now");
        assert_eq!(ago(now + 5_000, now), "just now");
        assert_eq!(ago(now - 60_000, now), "1 minute ago");
        assert_eq!(ago(now - 5 * 60_000, now), "5 minutes ago");
        assert_eq!(ago(now - 3 * 3_600_000, now), "3 hours ago");
        assert_eq!(ago(now - 2 * 86_400_000, now), "2 days ago");
        assert_eq!(ago(1_614_729_600_000, now), "Mar 3, 2021");
    }

    /// The TV app's `formatWhen` cases, on days kept at midnight UTC.
    #[test]
    fn when_something_comes_out_reads_by_calendar_day() {
        let at = |year: i32, month: time::Month, day: u8, hour: u8, minute: u8| {
            let date = time::Date::from_calendar_date(year, month, day).unwrap();
            let time = time::Time::from_hms(hour, minute, 0).unwrap();
            date.with_time(time).assume_utc().unix_timestamp() * 1000
        };
        let day = |month, day| at(2026, month, day, 0, 0);
        use time::Month::{January, October, September};
        // 22:00 in Paris (UTC+2), 20:00 UTC.
        let paris = 2 * 3600;
        let now = at(2026, October, 1, 20, 0);
        assert_eq!(when(day(October, 1), now, paris), "Today");
        assert_eq!(when(day(September, 20), now, paris), "Today", "out already");
        assert_eq!(when(day(October, 2), now, paris), "Tomorrow");
        assert_eq!(when(day(October, 3), now, paris), "In 2 days");
        assert_eq!(when(day(October, 8), now, paris), "In 7 days");
        assert_eq!(when(day(October, 12), now, paris), "Oct 12");
        assert_eq!(when(at(2027, January, 5, 0, 0), now, paris), "Jan 5, 2027");
        // At 1:30 in Paris, it is already the next day there.
        let late = at(2026, October, 1, 23, 30);
        assert_eq!(when(day(October, 2), late, paris), "Today");
        assert_eq!(when(day(October, 2), late, 0), "Tomorrow");
        // 23:30 in New York (UTC-4) is 3:30 UTC the next day: still October 1 there,
        // and the release day is read in UTC, not moved to the evening before.
        let new_york = -4 * 3600;
        let evening = at(2026, October, 2, 3, 30);
        assert_eq!(when(day(October, 2), evening, new_york), "Tomorrow");
        assert_eq!(when(day(October, 2), evening, 0), "Today");
    }

    #[test]
    fn durations_read_as_a_clock() {
        assert_eq!(duration(0), "0:00");
        assert_eq!(duration(83), "1:23");
        assert_eq!(duration(3725), "1:02:05");
    }

    #[test]
    fn sizes_are_1024_based() {
        assert_eq!(bytes(512), "512 bytes");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(25 * 1024 * 1024), "25 MB");
        assert_eq!(bytes(3_500_000), "3.3 MB");
        assert_eq!(bytes(5 * 1024 * 1024 * 1024), "5 GB");
        assert_eq!(bytes(10 * 1024 * 1024 - 1), "10 MB");
    }

    #[test]
    fn rates_and_exposures_read_like_a_camera() {
        assert_eq!(bitrate(12_400_000), "12.4 Mb/s");
        assert_eq!(bitrate(850_000), "850 kb/s");
        assert_eq!(bitrate(8_000_000), "8 Mb/s");
        assert_eq!(bitrate(999), "999 b/s");
        assert_eq!(decimals(29.97002997, 2), "29.97");
        assert_eq!(decimals(25., 2), "25");
        assert_eq!(video_codec("h264"), "H.264");
        assert_eq!(video_codec(" AVC1 "), "H.264");
        assert_eq!(video_codec("mjpeg"), "MJPEG");
        assert_eq!(
            exposure(Some(26), Some(1.8), Some("1/120"), Some(100)).unwrap(),
            "26 mm · ƒ/1.8 · 1/120 s · ISO 100"
        );
        assert_eq!(
            exposure(None, Some(2.), Some("2s"), None).unwrap(),
            "ƒ/2 · 2s"
        );
        assert_eq!(exposure(None, None, Some(" "), None), None);
    }

    #[test]
    fn initials_are_the_first_two_words() {
        assert_eq!(initials("Ada Lovelace"), "AL");
        assert_eq!(initials("ada"), "A");
        assert_eq!(initials("Jean Paul Sartre"), "JP");
        assert_eq!(initials(""), "");
    }

    #[cfg(feature = "mirror")]
    fn syncing(library: &str, fetched: u64, total: Option<u64>) -> LibrarySyncState {
        LibrarySyncState::Syncing(SyncProgress {
            library: library.into(),
            kind: SyncKind::Medias,
            fetched,
            total,
            full: true,
        })
    }

    #[cfg(feature = "mirror")]
    #[test]
    fn a_sync_says_how_far_it_is() {
        assert_eq!(
            sync_progress(Some(&syncing("l", 250, Some(1000)))),
            ("Syncing medias: 250 of 1000".to_owned(), Some(25.))
        );
        assert_eq!(sync_progress(Some(&syncing("l", 0, None))).1, None);
        assert_eq!(
            sync_progress(Some(&LibrarySyncState::Queued)).0,
            "Waiting for the other libraries…"
        );
    }

    #[cfg(feature = "mirror")]
    #[test]
    fn summarizes_the_sync() {
        let mut status = MirrorStatus {
            connection: ConnectionState::Connected,
            libraries: [
                ("a".to_owned(), LibrarySyncState::Synced(1)),
                ("b".to_owned(), LibrarySyncState::Synced(1)),
            ]
            .into(),
        };
        assert_eq!(sync_summary(&status, Some("a")), None);
        status
            .libraries
            .insert("b".into(), LibrarySyncState::Queued);
        assert_eq!(
            sync_summary(&status, Some("a")).as_deref(),
            Some("Syncing 1 library…")
        );
        status
            .libraries
            .insert("a".into(), syncing("a", 1000, Some(5000)));
        assert_eq!(
            sync_summary(&status, Some("a")).as_deref(),
            Some("Syncing medias: 1000 of 5000")
        );
        assert_eq!(
            sync_summary(&status, Some("b")).as_deref(),
            Some("Syncing 2 libraries…")
        );
    }
}
