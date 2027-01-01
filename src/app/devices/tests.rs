use serde_json::json;

use super::*;
use crate::app::MemoryTokenStore;

const MINUTE: i64 = 60_000;

fn devices(list: serde_json::Value) -> Vec<Device> {
    serde_json::from_value(list).unwrap()
}

#[test]
fn a_row_says_what_and_when_with_this_device_first() {
    let listed = devices(json!([
        { "id": "tv", "name": "Living room", "kind": "tv", "platform": "android",
          "version": "1.0.0", "key": "k", "signedIn": 0, "lastUsed": 5 * MINUTE, "current": false },
        { "id": "web", "browser": "Chrome", "os": "Windows", "signedIn": 0,
          "lastUsed": 4 * MINUTE, "current": false },
        { "id": "me", "name": "DESK", "kind": "computer", "platform": "windows",
          "version": "0.42.0", "key": "k", "signedIn": 0, "lastUsed": 3 * MINUTE, "current": true },
        { "id": "old", "signedIn": 0, "lastUsed": 2 * MINUTE, "current": false },
        { "id": "new", "name": "Watch", "kind": "watch", "platform": "watchos", "version": "",
          "key": "k", "signedIn": 0, "lastUsed": 0, "current": false },
        { "id": "page", "name": "Page", "kind": "computer", "platform": "unknown",
          "version": "1", "key": "k", "signedIn": 0, "lastUsed": 0, "current": false }
    ]));
    let views = views(&listed, 10 * MINUTE);
    let said: Vec<_> = (views.iter())
        .map(|view| (view.title.as_str(), view.detail.as_str(), view.can_rename))
        .collect();
    assert_eq!(
        said,
        [
            ("DESK", "Windows · 0.42.0 · This device", true),
            ("Living room", "Android · 1.0.0 · Used 5 minutes ago", true),
            ("Chrome on Windows", "Used 6 minutes ago", false),
            ("Unknown device", "Used 8 minutes ago", false),
            ("Watch", "watchos · Used 10 minutes ago", true),
            ("Page", "1 · Used 10 minutes ago", true),
        ]
    );
    assert!(views[0].current && !views[1].current);
    // A kind of a newer app is one without its own icon.
    assert_eq!(
        (views[1].kind, views[4].kind),
        (DeviceKind::Tv, DeviceKind::Unknown)
    );
    assert_eq!(views[1].sign_out_question(), "Sign out “Living room”?");
}

#[test]
fn only_a_rename_says_the_device_is_gone() {
    let refused = |status| Error::from_status(status, Some("/api/devices/tv"), b"");
    assert_eq!(
        rename_failure(&refused(404)),
        "Couldn’t rename the device: it isn’t signed in anymore."
    );
    assert!(!failure("sign out the device", &refused(404)).contains("signed in anymore"));
    assert_eq!(
        rename_failure(&refused(401)),
        format!("Couldn’t rename the device: {}", text::SESSION_EXPIRED)
    );
}

#[test]
fn the_key_is_made_once_and_again_when_what_is_kept_is_none() {
    let store = MemoryTokenStore::default();
    let key = device_key(&store).unwrap();
    assert_eq!(device_key(&store).unwrap().public(), key.public());

    let broken = MemoryTokenStore::with_token("not a key");
    let made = device_key(&broken).unwrap();
    assert_eq!(device_key(&broken).unwrap().public(), made.public());
}

#[test]
fn a_store_that_does_not_keep_the_key_is_an_error() {
    struct ReadOnly;
    impl TokenStore for ReadOnly {
        fn load(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn save(&self, _: &str) -> Result<(), String> {
            Err("read-only".into())
        }
        fn clear(&self) -> Result<(), String> {
            Ok(())
        }
    }
    assert_eq!(device_key(&ReadOnly).unwrap_err(), "read-only");
}

#[test]
fn a_device_without_a_name_is_called_by_its_platform() {
    let device = ThisDevice {
        name: "  ".into(),
        kind: DeviceKind::Computer,
        version: "1".into(),
        key: device_key(&MemoryTokenStore::default()).unwrap(),
    };
    let info = device.info();
    assert_eq!(info.name, platform_name(std::env::consts::OS));
    assert_eq!(info.key, device.key.public_text());
    // The private key is never what is told, nor shown.
    let told = format!("{}{device:?}", json!(info));
    assert!(!told.contains(&device.key.secret_text()));
}
