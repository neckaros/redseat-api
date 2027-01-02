//! The error type of the crate. Its kinds follow the TypeScript `RedseatErrorKind`
//! (`@redseat/api` `transport.ts`), plus a few for sign-in and encryption.

use crate::types::request_processing::MediaReadiness;

/// What went wrong, without the details. Mirrors the TS `RedseatErrorKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The server or the cloud could not be reached.
    Network,
    /// No answer in time.
    Timeout,
    /// 401: missing, expired or refused credentials.
    Unauthorized,
    /// 403.
    Forbidden,
    /// 404.
    NotFound,
    /// 5xx.
    Server,
    /// The caller cancelled the operation.
    Cancelled,
    /// The answer could not be read (not JSON, wrong shape...).
    MalformedResponse,
    /// Any other transport failure, or a client that lacks what the call needs.
    Transport,
    /// The Google sign-in failed (refused consent, wrong `state`, token exchange error).
    SignIn,
    /// An encrypted library needs its passphrase first.
    PassphraseRequired,
    /// The passphrase does not decrypt the library.
    InvalidPassphrase,
    /// Encrypted data could not be decrypted.
    Crypto,
    /// A restored encrypted library takes nothing until an admin confirms it
    /// ([`Error::KeyringNotConfirmed`]).
    KeyringNotConfirmed,
    /// 409: what the change was made from has changed on the server since
    /// ([`Error::ChangedSinceRead`]).
    ChangedSinceRead,
    /// The local copy of a server (feature `mirror`) could not be read or written.
    Storage,
    /// 409 from a read of a media or a source that waits: for the user's choice, or
    /// being prepared ([`Error::readiness`]).
    NotReady,
    /// 409 from an add: the library has the item already ([`Error::Duplicate`]).
    Duplicate,
    /// A file kept offline would pass the storage limit ([`Error::StorageLimit`]).
    StorageLimit,
    /// The server has no address that works away from its network
    /// ([`Error::NoPublicAddress`]).
    NoPublicAddress,
}

/// The error of every fallible call of the crate.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("{message}")]
    Network {
        message: String,
        path: Option<String>,
    },
    #[error("{message}")]
    Timeout {
        message: String,
        path: Option<String>,
    },
    #[error("{message}")]
    Unauthorized {
        message: String,
        status: Option<u16>,
        path: Option<String>,
    },
    #[error("{message}")]
    Forbidden {
        message: String,
        path: Option<String>,
    },
    #[error("{message}")]
    NotFound {
        message: String,
        path: Option<String>,
    },
    #[error("{message}")]
    Server {
        message: String,
        status: u16,
        path: Option<String>,
    },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    MalformedResponse {
        message: String,
        path: Option<String>,
    },
    #[error("{message}")]
    Transport {
        message: String,
        status: Option<u16>,
        path: Option<String>,
    },
    #[error("{message}")]
    SignIn { message: String },
    #[error("the library is encrypted: set its passphrase first")]
    PassphraseRequired,
    #[error("invalid passphrase: it does not decrypt the library")]
    InvalidPassphrase,
    #[error(transparent)]
    Crypto(#[from] redseat_crypto::Error),
    /// The same, for the second version of the format.
    #[error(transparent)]
    CryptoV2(#[from] redseat_crypto::v2::Error),
    /// A library encrypted by its clients, restored from a backup: its keys name the
    /// library it was. It can be read; to write to it, an admin confirms it first
    /// (`Mirror::confirm_library`).
    #[error(
        "This library was restored from a backup. Its admin has to confirm it before anything is added or changed in it."
    )]
    KeyringNotConfirmed,
    /// A change the server refused with 409: another device changed the item first. Read
    /// it again, and make the change from there.
    #[error("{message}")]
    ChangedSinceRead {
        /// The media, or the library for a change of its keys.
        id: String,
        message: String,
        path: Option<String>,
    },
    #[error("{message}")]
    Storage { message: String },
    /// A read the server refused with 409 and a `MediaReadiness`: what the media or
    /// the source waits for ([`Error::readiness`]).
    #[error("This media isn’t ready to play.")]
    NotReady(Box<MediaReadiness>),
    /// An add the server refused with 409: the library has the item already.
    #[error("{message}")]
    Duplicate {
        /// The item already there: a media's id for a file sent.
        id: String,
        message: String,
        path: Option<String>,
    },
    /// A file to keep offline does not fit in the storage limit the user set
    /// (`app::downloads::DownloadSettings`).
    #[error("{message}")]
    StorageLimit {
        /// Bytes it needs; `None` when its size is unknown.
        needed: Option<u64>,
        /// Bytes left under the limit.
        left: u64,
        message: String,
    },
    /// A link to share was asked of a server known at no public address: one on its
    /// home network would not open elsewhere.
    #[error(
        "This server can't be reached from outside its network, so a link to it would not work. Set up remote access on the server first."
    )]
    NoPublicAddress,
}

/// Result type of the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// The kind of the error.
    pub fn kind(&self) -> ErrorKind {
        match self {
            Error::Network { .. } => ErrorKind::Network,
            Error::Timeout { .. } => ErrorKind::Timeout,
            Error::Unauthorized { .. } => ErrorKind::Unauthorized,
            Error::Forbidden { .. } => ErrorKind::Forbidden,
            Error::NotFound { .. } => ErrorKind::NotFound,
            Error::Server { .. } => ErrorKind::Server,
            Error::Cancelled { .. } => ErrorKind::Cancelled,
            Error::MalformedResponse { .. } => ErrorKind::MalformedResponse,
            Error::Transport { .. } => ErrorKind::Transport,
            Error::SignIn { .. } => ErrorKind::SignIn,
            Error::PassphraseRequired => ErrorKind::PassphraseRequired,
            Error::InvalidPassphrase => ErrorKind::InvalidPassphrase,
            Error::Crypto(_) | Error::CryptoV2(_) => ErrorKind::Crypto,
            Error::KeyringNotConfirmed => ErrorKind::KeyringNotConfirmed,
            Error::ChangedSinceRead { .. } => ErrorKind::ChangedSinceRead,
            Error::Storage { .. } => ErrorKind::Storage,
            Error::NotReady(_) => ErrorKind::NotReady,
            Error::Duplicate { .. } => ErrorKind::Duplicate,
            Error::StorageLimit { .. } => ErrorKind::StorageLimit,
            Error::NoPublicAddress => ErrorKind::NoPublicAddress,
        }
    }

    /// The HTTP status (or its equivalent in another transport), when there was one.
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Unauthorized { status, .. } | Error::Transport { status, .. } => *status,
            Error::Forbidden { .. } => Some(403),
            Error::NotFound { .. } => Some(404),
            Error::Server { status, .. } => Some(*status),
            Error::NotReady(_) | Error::Duplicate { .. } | Error::ChangedSinceRead { .. } => {
                Some(409)
            }
            _ => None,
        }
    }

    /// The request path, when the error is tied to one.
    pub fn path(&self) -> Option<&str> {
        match self {
            Error::Network { path, .. }
            | Error::Timeout { path, .. }
            | Error::Unauthorized { path, .. }
            | Error::Forbidden { path, .. }
            | Error::NotFound { path, .. }
            | Error::Server { path, .. }
            | Error::MalformedResponse { path, .. }
            | Error::Transport { path, .. }
            | Error::Duplicate { path, .. }
            | Error::ChangedSinceRead { path, .. } => path.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn transport(message: impl Into<String>) -> Self {
        Error::Transport {
            message: message.into(),
            status: None,
            path: None,
        }
    }

    pub(crate) fn malformed(message: impl Into<String>, path: Option<&str>) -> Self {
        Error::MalformedResponse {
            message: message.into(),
            path: path.map(str::to_owned),
        }
    }

    /// A failure of the local storage.
    pub fn storage(message: impl Into<String>) -> Self {
        Error::Storage {
            message: message.into(),
        }
    }

    pub(crate) fn sign_in(message: impl Into<String>) -> Self {
        Error::SignIn {
            message: message.into(),
        }
    }

    /// What a read refused with 409 waits for: the user's choice, or a preparation
    /// under way.
    pub fn readiness(&self) -> Option<&MediaReadiness> {
        match self {
            Error::NotReady(readiness) => Some(readiness),
            _ => None,
        }
    }

    /// The error for a non-success HTTP status. The message is the `message`, `code` or
    /// `error` field of a JSON body when there is one, as in the mobile app's `failure()`.
    pub fn from_status(status: u16, path: Option<&str>, body: &[u8]) -> Self {
        let path = path.map(str::to_owned);
        // Not ready: the server's body is the readiness itself.
        if status == 409
            && let Ok(readiness) = serde_json::from_slice::<MediaReadiness>(body)
        {
            return Error::NotReady(Box::new(readiness));
        }
        let message = body_message(body).unwrap_or_else(|| format!("HTTP {status}"));
        if status == 409
            && let Some(id) = refused_id(body, "DUPLICATE")
        {
            return Error::Duplicate { id, message, path };
        }
        if status == 409
            && let Some(id) = refused_id(body, "CHANGED_SINCE_READ")
        {
            let message = "Another device changed it at the same time. Try again.".to_owned();
            return Error::ChangedSinceRead { id, message, path };
        }
        match status {
            401 => Error::Unauthorized {
                message,
                status: Some(status),
                path,
            },
            403 => Error::Forbidden { message, path },
            404 => Error::NotFound { message, path },
            500.. => Error::Server {
                message,
                status,
                path,
            },
            _ => Error::Transport {
                message,
                status: Some(status),
                path,
            },
        }
    }
}

/// The item a refused request names, when the server's error is this `kind`: `DUPLICATE`
/// names the one already there
/// (`{"error":{"value":{"type":"DUPLICATE","id":"..."}}}`).
fn refused_id(body: &[u8], kind: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let error = &value["error"]["value"];
    (error["type"] == kind)
        .then(|| error["id"].as_str().map(str::to_owned))
        .flatten()
}

/// The message of an error's JSON body: a top-level field, or the Redseat server's
/// envelope (`{"error":{"value":{"type":"Custom","message":"..."},"reqUuid":"..."}}`).
fn body_message(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let text = |value: &serde_json::Value| {
        (value.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    (["message", "code", "error", "error_description"].iter())
        .find_map(|field| value.get(field).and_then(text))
        .or_else(|| text(&value["error"]["value"]["message"]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_statuses_like_the_ts_transport() {
        assert_eq!(
            Error::from_status(401, None, b"").kind(),
            ErrorKind::Unauthorized
        );
        assert_eq!(
            Error::from_status(403, None, b"").kind(),
            ErrorKind::Forbidden
        );
        assert_eq!(
            Error::from_status(404, None, b"").kind(),
            ErrorKind::NotFound
        );
        assert_eq!(Error::from_status(502, None, b"").kind(), ErrorKind::Server);
        assert_eq!(
            Error::from_status(400, None, b"").kind(),
            ErrorKind::Transport
        );
        assert_eq!(Error::from_status(400, None, b"").status(), Some(400));
    }

    #[test]
    fn reads_the_message_of_a_json_body() {
        let error = Error::from_status(400, Some("/x"), br#"{"code":"INVALID_TOKEN"}"#);
        assert_eq!(error.to_string(), "INVALID_TOKEN");
        assert_eq!(error.path(), Some("/x"));
        assert_eq!(
            Error::from_status(400, None, b"<html>").to_string(),
            "HTTP 400"
        );
        // The Redseat server's envelope.
        let body = br#"{"error":{"value":{"type":"Custom","message":"ai is the models' folder"},"reqUuid":"u1"}}"#;
        assert_eq!(
            Error::from_status(400, None, body).to_string(),
            "ai is the models' folder"
        );
        // A typed error without a message: none.
        let body = br#"{"error":{"value":{"type":"NOT_FOUND"},"reqUuid":"u1"}}"#;
        assert_eq!(Error::from_status(409, None, body).to_string(), "HTTP 409");
    }

    #[test]
    fn a_refused_duplicate_names_the_item_there() {
        let body =
            br#"{"error":{"value":{"type":"DUPLICATE","id":"m1","element":{}},"reqUuid":"u1"}}"#;
        let error = Error::from_status(409, Some("/x"), body);
        assert!(matches!(&error, Error::Duplicate { id, .. } if id == "m1"));
        assert_eq!(
            (error.kind(), error.status(), error.path()),
            (ErrorKind::Duplicate, Some(409), Some("/x"))
        );
    }
}
