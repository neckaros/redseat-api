//! The devices the user is signed in on, as an app lists them, and what this one tells of
//! itself.
//!
//! A device is a signed-in app: signing it out from another one ends its session, and it
//! leaves the list. The cloud lists every session of the user, those of the web site and of
//! older apps too, which say no more than their browser: they can't be renamed, only signed
//! out.
//!
//! - **This device**: [`ThisDevice`], given once to
//!   [`Account::with_device`](crate::app::account::Account::with_device), which tells the
//!   cloud at each start and sign-in. Its key pair is made on its first run and kept with
//!   the app's secrets ([`device_key`]): the cloud gets the public one, for the other
//!   devices.
//! - **The list**: `Account::devices`, then [`views`]. The app reads it when it shows the
//!   page, and again after a change (`Account::rename_device`, `Account::sign_out_device`).

use redseat_crypto::device::DeviceKey;

use crate::app::{TokenStore, text};
use crate::cloud::{Device, DeviceInfo, DeviceKind};
use crate::error::{Error, ErrorKind};

#[cfg(test)]
mod tests;

/// What the page says under its title.
pub const DESCRIPTION: &str =
    "Where you’re signed in. Sign out a device you no longer use, or don’t recognize.";

/// Under the question of [`DeviceView::sign_out_question`].
pub const SIGN_OUT_DETAIL: &str =
    "It can still open your servers for up to 6 hours, then asks to sign in again.";

/// The title of a device that says nothing of itself.
const UNKNOWN_DEVICE: &str = "Unknown device";

/// The device the app runs on.
#[derive(Debug, Clone)]
pub struct ThisDevice {
    /// Its own name: its model, or the computer's.
    pub name: String,
    pub kind: DeviceKind,
    /// The app's version.
    pub version: String,
    /// See [`device_key`].
    pub key: DeviceKey,
}

impl ThisDevice {
    /// What the cloud is told.
    pub fn info(&self) -> DeviceInfo {
        let name = match self.name.trim() {
            "" => known_platform(std::env::consts::OS).unwrap_or(UNKNOWN_DEVICE),
            name => name,
        };
        DeviceInfo {
            name: name.to_owned(),
            kind: self.kind,
            platform: std::env::consts::OS.to_owned(),
            version: self.version.clone(),
            key: self.key.public_text(),
        }
    }
}

/// The key pair of this device, from `store`: a store of its own, beside the session
/// token's (another account of the same credential service, another file). Made on the first
/// run, and again when what is kept is no key. An error when the store can't be read or
/// written: the key must stay the same from one run to the next.
pub fn device_key(store: &dyn TokenStore) -> Result<DeviceKey, String> {
    if let Some(key) = (store.load()?).and_then(|kept| DeviceKey::from_secret_text(&kept).ok()) {
        return Ok(key);
    }
    let key = DeviceKey::generate().map_err(|error| error.to_string())?;
    store.save(&key.secret_text())?;
    Ok(key)
}

/// A device's row.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DeviceView {
    pub id: String,
    /// "Living room", or "Chrome on Windows" for one without a name.
    pub title: String,
    /// "Android · 1.0.0 · Used 5 minutes ago", or "This device" for its last part.
    pub detail: String,
    /// Its icon.
    pub kind: DeviceKind,
    /// The one the app runs on. It signs out with the app's own Sign out.
    pub current: bool,
    pub can_rename: bool,
}

impl DeviceView {
    fn new(device: &Device, now: i64) -> Self {
        let used = match device.current {
            true => "This device".to_owned(),
            false => format!("Used {}", text::ago(device.last_used, now)),
        };
        let platform = device.platform.as_deref().and_then(known_platform);
        let detail: Vec<&str> = [platform, device.version.as_deref(), Some(&used)]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        DeviceView {
            id: device.id.clone(),
            title: title(device),
            detail: detail.join(" · "),
            kind: device.kind.unwrap_or(DeviceKind::Unknown),
            current: device.current,
            can_rename: device.name.is_some(),
        }
    }

    /// "Sign out “Living room”?"
    pub fn sign_out_question(&self) -> String {
        format!("Sign out “{}”?", self.title)
    }
}

/// The rows of `devices`: this one first, then as listed, the last used first. `now` in
/// Unix milliseconds.
pub fn views(devices: &[Device], now: i64) -> Vec<DeviceView> {
    let mut views: Vec<_> = (devices.iter())
        .map(|device| DeviceView::new(device, now))
        .collect();
    views.sort_by_key(|view| !view.current);
    views
}

/// Why something about the devices failed: "Couldn’t sign out the device: …". For a rename,
/// [`rename_failure`].
pub fn failure(action: &str, error: &Error) -> String {
    let reason = match error.kind() {
        ErrorKind::Unauthorized => text::SESSION_EXPIRED.to_owned(),
        _ => text::cloud_error(error),
    };
    format!("Couldn’t {action}: {reason}")
}

/// Why a device could not be renamed. Only a rename is refused for a device signed out
/// meanwhile: signing it out again is no error.
pub fn rename_failure(error: &Error) -> String {
    let action = "rename the device";
    match error.kind() {
        ErrorKind::NotFound => format!("Couldn’t {action}: it isn’t signed in anymore."),
        _ => failure(action, error),
    }
}

fn title(device: &Device) -> String {
    let given = |value: &Option<String>| value.clone().filter(|value| !value.trim().is_empty());
    match (
        given(&device.name),
        given(&device.browser),
        given(&device.os),
    ) {
        (Some(name), _, _) => name,
        (None, Some(browser), Some(os)) => format!("{browser} on {os}"),
        (None, Some(one), None) | (None, None, Some(one)) => one,
        (None, None, None) => UNKNOWN_DEVICE.to_owned(),
    }
}

/// [`platform_name`], none for "unknown": what Rust calls the system of a web build.
fn known_platform(platform: &str) -> Option<&str> {
    (platform != "unknown").then(|| platform_name(platform))
}

/// A platform's own spelling; one unknown here as it is.
fn platform_name(platform: &str) -> &str {
    match platform {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        "ios" => "iOS",
        "android" => "Android",
        other => other,
    }
}
