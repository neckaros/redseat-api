//! Who is signed in, as the screens show it, and how each result changes it. No I/O:
//! the app runs the restore, the sign-in and the sign-out with
//! [`CloudClient`](crate::CloudClient) and its [`TokenStore`], and hands their results
//! here.

use crate::cloud::{CloudServer, CloudUser};

use super::text;

/// Said when the cloud no longer knows the saved session.
pub const EXPIRED: &str = "Your session expired. Sign in again.";

/// Keeps the cloud session token between runs: the OS credential store (Windows
/// Credential Manager, the Keychain...). Calls may block on the OS. The token is a
/// credential: never log it.
pub trait TokenStore: Send + Sync {
    /// The saved token, if any.
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, token: &str) -> Result<(), String>;
    /// Forgets the token. Not an error when there is none.
    fn clear(&self) -> Result<(), String>;
}

/// A cloud session open on this device. The token never reaches a screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedIn {
    /// The cloud's id of the person: what their local data is kept under.
    pub id: String,
    /// Their name, else their email, else their id.
    pub user: String,
    /// Their email, "" when the cloud gave none.
    pub email: String,
    pub token: String,
}

impl SignedIn {
    pub fn new(token: String, user: &CloudUser) -> SignedIn {
        SignedIn {
            id: user.id.clone(),
            user: (user.name.clone())
                .or_else(|| user.email.clone())
                .unwrap_or_else(|| user.id.clone()),
            email: user.email.clone().unwrap_or_default(),
            token,
        }
    }
}

/// Where the session stands.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum Phase {
    /// The saved session has not been read yet.
    #[default]
    Unknown,
    Out,
    In(SignedIn),
    /// The restore or the sign-in failed, worded for the screen.
    Failed(String),
}

/// What a screen shows of the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    /// Nothing yet: the saved session is being read.
    Unknown,
    Out,
    In,
    Failed,
}

/// The session as a screen shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionView {
    pub kind: SessionKind,
    pub user: String,
    pub email: String,
    /// The avatar's.
    pub initials: String,
    /// Why it failed; signed out, why sign-in is unavailable.
    pub message: String,
    pub can_sign_in: bool,
}

/// The session and the servers it lists.
#[derive(Debug, Default)]
pub struct Session {
    pub phase: Phase,
    /// Why sign-in cannot start on this build or platform.
    pub unavailable: Option<String>,
    /// The session's servers, once listed, or why they could not be.
    pub servers: Option<Result<Vec<CloudServer>, String>>,
}

impl Session {
    /// A restore or a sign-in finished: a session, none (nothing saved, or the sign-in
    /// was cancelled), or why it failed.
    pub fn settle(&mut self, signed: Result<Option<SignedIn>, String>) {
        self.servers = None;
        self.phase = match signed {
            Ok(Some(session)) => Phase::In(session),
            Ok(None) => Phase::Out,
            Err(message) => Phase::Failed(message),
        };
    }

    /// Signs out here, at once: the token to forget, if there was a session.
    pub fn sign_out(&mut self) -> Option<String> {
        self.servers = None;
        match std::mem::replace(&mut self.phase, Phase::Out) {
            Phase::In(session) => Some(session.token),
            _ => None,
        }
    }

    /// The person signed in.
    pub fn signed_in(&self) -> Option<&SignedIn> {
        match &self.phase {
            Phase::In(session) => Some(session),
            _ => None,
        }
    }

    pub fn token(&self) -> Option<String> {
        self.signed_in().map(|session| session.token.clone())
    }

    pub fn view(&self) -> SessionView {
        let unavailable = self.unavailable.clone().unwrap_or_default();
        let (kind, user, email, message) = match &self.phase {
            Phase::Unknown => (SessionKind::Unknown, "", "", String::new()),
            Phase::Out => (SessionKind::Out, "", "", unavailable),
            Phase::In(session) => (
                SessionKind::In,
                &*session.user,
                &*session.email,
                String::new(),
            ),
            Phase::Failed(message) => (SessionKind::Failed, "", "", message.clone()),
        };
        SessionView {
            kind,
            initials: text::initials(user),
            user: user.into(),
            email: email.into(),
            message,
            can_sign_in: self.unavailable.is_none(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ada() -> SignedIn {
        SignedIn {
            id: "u1".into(),
            user: "Ada Lovelace".into(),
            email: "ada@example.com".into(),
            token: "t1".into(),
        }
    }

    #[test]
    fn a_person_is_shown_by_name_else_email_else_id() {
        let user = |name: Option<&str>, email: Option<&str>| CloudUser {
            id: "u1".into(),
            name: name.map(Into::into),
            email: email.map(Into::into),
            image: None,
        };
        let named = SignedIn::new("t".into(), &user(Some("Ada"), Some("a@x")));
        assert_eq!((named.user.as_str(), named.email.as_str()), ("Ada", "a@x"));
        assert_eq!(
            SignedIn::new("t".into(), &user(None, Some("a@x"))).user,
            "a@x"
        );
        let bare = SignedIn::new("t".into(), &user(None, None));
        assert_eq!((bare.user.as_str(), bare.email.as_str()), ("u1", ""));
    }

    #[test]
    fn nothing_is_shown_until_the_saved_session_is_read() {
        let session = Session::default();
        assert_eq!(session.view().kind, SessionKind::Unknown);
        assert!(session.view().can_sign_in);
    }

    #[test]
    fn a_sign_in_then_a_sign_out() {
        let mut session = Session::default();
        session.settle(Ok(Some(ada())));
        let view = session.view();
        assert_eq!(
            (view.kind, view.user.as_str()),
            (SessionKind::In, "Ada Lovelace")
        );
        assert_eq!(
            (view.email.as_str(), view.initials.as_str()),
            ("ada@example.com", "AL")
        );
        assert_eq!(session.token().as_deref(), Some("t1"));

        session.servers = Some(Ok(Vec::new()));
        assert_eq!(session.sign_out().as_deref(), Some("t1"));
        assert_eq!(session.view().kind, SessionKind::Out);
        assert_eq!(session.token(), None);
        assert!(session.servers.is_none());
        // Twice: nothing left to forget.
        assert_eq!(session.sign_out(), None);
    }

    #[test]
    fn a_cancelled_sign_in_is_signed_out_without_an_error() {
        let mut session = Session::default();
        session.settle(Err("refused".into()));
        session.settle(Ok(None));
        let view = session.view();
        assert_eq!((view.kind, view.message.as_str()), (SessionKind::Out, ""));
    }

    #[test]
    fn a_failure_says_its_message() {
        let mut session = Session::default();
        session.settle(Err("The Redseat cloud refused this Google account.".into()));
        let view = session.view();
        assert_eq!(view.kind, SessionKind::Failed);
        assert_eq!(
            view.message,
            "The Redseat cloud refused this Google account."
        );
        assert_eq!(session.token(), None);
    }

    #[test]
    fn signed_out_says_why_sign_in_is_unavailable() {
        let mut session = Session {
            unavailable: Some("Sign-in is not configured.".into()),
            ..Session::default()
        };
        session.settle(Ok(None));
        let view = session.view();
        assert!(!view.can_sign_in);
        assert_eq!(view.message, "Sign-in is not configured.");
    }
}
