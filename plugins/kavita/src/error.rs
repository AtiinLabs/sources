//! Errors the user can act on.
//!
//! Each one is a full sentence that says what to do, and carries the category Ito acts on:
//! missing settings and rejected credentials offer the plugin's settings. They carry an HTTP
//! status at most: never a response body, a header, a URL or a credential. Kavita's own error
//! bodies hold stack traces and server paths, so none of it is ever repeated.
//!
//! Inside the plugin a problem is a [`Failure`], so a caller can tell a missing setting from
//! a rejected sign-in without reading a sentence; it becomes an [`Error`] at the boundary
//! (`?` in a function that returns `ito_rs::Result` converts it).

use std::fmt;

use ito_rs::Error;

use crate::settings::AuthKind;

/// What a 403 means on an endpoint only administrators may call.
pub const ADMIN_REQUIRED: &str =
    "Kavita denied this (HTTP 403). It needs an administrator account.";

pub const NOT_CONFIGURED: &str =
    "Add your Kavita server URL and API key in the Kavita plugin settings.";
pub const MISSING_CREDENTIALS: &str =
    "Add your Kavita API key, or your username and password, in the Kavita plugin settings.";
const UNREACHABLE: &str =
    "Couldn't connect to Kavita. Check the server URL and that the server is running.";
const UNREADABLE: &str =
    "Kavita sent a response Ito couldn't read. Check that the server URL points to Kavita.";
const IMAGE_PATH: &str = "Kavita images must be requested with a path Ito knows how to build.";

pub type Result<T, E = Failure> = std::result::Result<T, E>;

/// Why an operation failed.
#[derive(Debug)]
pub enum Failure {
    /// No usable server URL.
    NotConfigured,
    /// A server URL but nothing to authenticate with.
    MissingCredentials,
    /// The server refused the credentials (HTTP 401) or the account (HTTP 403). Holds the
    /// sentence for the user.
    Rejected(String),
    /// A 403 on an endpoint only administrators may call: the account lacks the role, which
    /// is not a rejected sign-in.
    AdminRequired,
    /// The host could not perform the request at all.
    Unreachable,
    /// Anything else: a response that isn't Kavita's JSON, an unexpected status, a refused
    /// image path, or an error from the host itself.
    Other(Error),
    /// The plugin refused to act, before or instead of asking the server: a fixed diagnostic
    /// code a sync result can carry, with the sentence for the user.
    Refused {
        code: &'static str,
        message: &'static str,
    },
}

/// The sentence for the user: what [`Error`] carries for the same failure, without the prefix
/// the SDK puts on the categories it only names.
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::NotConfigured => f.write_str(NOT_CONFIGURED),
            Failure::MissingCredentials => f.write_str(MISSING_CREDENTIALS),
            Failure::Rejected(message) => f.write_str(message),
            Failure::AdminRequired => f.write_str(ADMIN_REQUIRED),
            Failure::Unreachable => f.write_str(UNREACHABLE),
            Failure::Other(
                Error::Host(message)
                | Error::NeedsSetup(message)
                | Error::Unauthorized(message)
                | Error::Net(message)
                | Error::Server(message)
                | Error::NotFound(message),
            ) => f.write_str(message),
            Failure::Other(other) => write!(f, "{other}"),
            Failure::Refused { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Failure::Other(error) => Some(error),
            _ => None,
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Failure::Other(error)
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::NotConfigured => Error::NeedsSetup(NOT_CONFIGURED.to_owned()),
            Failure::MissingCredentials => Error::NeedsSetup(MISSING_CREDENTIALS.to_owned()),
            Failure::Rejected(message) => Error::Unauthorized(message),
            Failure::AdminRequired => Error::Unauthorized(ADMIN_REQUIRED.to_owned()),
            Failure::Unreachable => Error::Net(UNREACHABLE.to_owned()),
            Failure::Other(error) => error,
            Failure::Refused { message, .. } => Error::Host(message.to_owned()),
        }
    }
}

fn other(message: impl Into<String>) -> Failure {
    Failure::Other(Error::Host(message.into()))
}

/// The request body could not be serialised.
pub fn unencodable_request(err: impl std::fmt::Display) -> Failure {
    other(format!("Couldn't encode a request for Kavita: {err}"))
}

/// No usable server URL.
pub fn not_configured() -> Failure {
    Failure::NotConfigured
}

/// A server URL but nothing to authenticate with.
pub fn missing_credentials() -> Failure {
    Failure::MissingCredentials
}

/// The host could not perform the request at all.
pub fn unreachable() -> Failure {
    Failure::Unreachable
}

/// The server answered with something that is not the JSON Kavita documents.
pub fn unreadable_response() -> Failure {
    other(UNREADABLE)
}

pub fn invalid_image_path() -> Failure {
    other(IMAGE_PATH)
}

pub fn invalid_key() -> Failure {
    refused(
        "key.invalid",
        "Kavita can't use an invalid series, chapter or library key.",
    )
}

/// A request Ito or the page asked for which the plugin will not make.
pub fn refused(code: &'static str, message: &'static str) -> Failure {
    Failure::Refused { code, message }
}

/// Like [`check_status`], but only a 200 or 204 is an acknowledgment. Kavita answers writes
/// with an empty or one-line 200, so any other 2xx (a gateway's sign-in page, say) was not
/// Kavita applying the request and must not be reported as success.
pub fn check_acknowledged(status: i32, auth: AuthKind) -> Result<()> {
    check_status(status, auth)?;
    if matches!(status, 200 | 204) {
        Ok(())
    } else {
        Err(other(format!(
            "Kavita returned an unexpected response (HTTP {status})."
        )))
    }
}

/// The failure for an endpoint that only administrators may call.
pub fn admin_required() -> Failure {
    Failure::AdminRequired
}

/// Like [`check_acknowledged`] for an administrator-only endpoint, where a 403 says the account
/// lacks the role rather than that library access is missing.
pub fn check_admin_acknowledged(status: i32, auth: AuthKind) -> Result<()> {
    if status == 403 {
        return Err(admin_required());
    }
    check_acknowledged(status, auth)
}

/// A write whose effect Kavita's own state does not show afterwards: its outcome is unknown.
pub fn unconfirmed_change() -> Failure {
    other("Kavita did not confirm the change. Its outcome is unknown; refresh before trying again.")
}

/// The result of reading state back after Kavita acknowledged a write. A read that fails then
/// says nothing about the write, which went through: whatever the read's own failure was, the
/// change is unconfirmed, never "couldn't connect".
pub fn after_write<T>(read: Result<T>) -> Result<T> {
    read.map_err(|_| unconfirmed_change())
}

/// `Ok` for a 2xx status, otherwise the sentence for that failure.
///
/// A request that never reached the server (no route to the host, a bad URL, a TLS failure)
/// comes back from `send` as an error, not a status, so a 5xx here is the server's own.
pub fn check_status(status: i32, auth: AuthKind) -> Result<()> {
    let failure = match status {
        200..=299 => return Ok(()),
        401 => Failure::Rejected(match auth {
            AuthKind::ApiKey => "Kavita rejected the API key (HTTP 401).".to_owned(),
            AuthKind::Password => "Kavita rejected the username or password (HTTP 401).".to_owned(),
        }),
        403 => Failure::Rejected(
            "Kavita denied access (HTTP 403). Check this account's roles and library access."
                .to_owned(),
        ),
        404 => Failure::Other(Error::NotFound(
            "Kavita couldn't find that (HTTP 404). Check the server URL, or the item may have been removed, or this account may not have access to it."
                .to_owned(),
        )),
        500..=599 => Failure::Other(Error::Server(format!(
            "Kavita had a server error (HTTP {status}). Try again later."
        ))),
        _ => other(format!(
            "Kavita returned an unexpected response (HTTP {status})."
        )),
    };
    Err(failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::message;

    #[test]
    fn sdk_errors_propagate_through_api_results_without_losing_their_type() {
        fn propagate(result: ito_rs::Result<()>) -> Result<()> {
            result?;
            Ok(())
        }
        assert!(matches!(
            propagate(Err(Error::Unsupported)),
            Err(Failure::Other(Error::Unsupported))
        ));
        let error: Error = propagate(Err(Error::Host("Invalid EPUB resource path.".into())))
            .unwrap_err()
            .into();
        assert!(matches!(error, Error::Host(_)));
        assert_eq!(message(error), "Invalid EPUB resource path.");
    }

    #[test]
    fn success_statuses_pass() {
        for status in [200, 201, 204, 299] {
            assert!(check_status(status, AuthKind::ApiKey).is_ok(), "{status}");
        }
    }

    #[test]
    fn a_rejected_credential_is_named_by_the_way_it_was_given() {
        assert_eq!(
            message(check_status(401, AuthKind::ApiKey).unwrap_err()),
            "Kavita rejected the API key (HTTP 401)."
        );
        assert_eq!(
            message(check_status(401, AuthKind::Password).unwrap_err()),
            "Kavita rejected the username or password (HTTP 401)."
        );
    }

    #[test]
    fn other_failures_say_what_to_check() {
        assert_eq!(
            message(check_status(403, AuthKind::ApiKey).unwrap_err()),
            "Kavita denied access (HTTP 403). Check this account's roles and library access."
        );
        for status in [500, 502, 503, 599] {
            assert_eq!(
                message(check_status(status, AuthKind::ApiKey).unwrap_err()),
                format!("Kavita had a server error (HTTP {status}). Try again later.")
            );
        }
        for status in [301, 400, 418] {
            assert_eq!(
                message(check_status(status, AuthKind::ApiKey).unwrap_err()),
                format!("Kavita returned an unexpected response (HTTP {status}).")
            );
        }
    }

    #[test]
    fn each_failure_carries_the_category_ito_acts_on() {
        use ito_rs::error::ErrorCategory;
        let category = |failure: Failure| Error::from(failure).category();
        let key = AuthKind::ApiKey;

        assert_eq!(category(not_configured()), ErrorCategory::NeedsSetup);
        assert_eq!(category(missing_credentials()), ErrorCategory::NeedsSetup);
        assert_eq!(
            category(check_status(401, key).unwrap_err()),
            ErrorCategory::Unauthorized
        );
        assert_eq!(
            category(check_status(403, key).unwrap_err()),
            ErrorCategory::Unauthorized
        );
        assert_eq!(category(unreachable()), ErrorCategory::Network);
        assert_eq!(
            category(check_status(404, key).unwrap_err()),
            ErrorCategory::NotFound
        );
        assert_eq!(
            category(check_status(503, key).unwrap_err()),
            ErrorCategory::Server
        );
        assert_eq!(category(unreadable_response()), ErrorCategory::Other);
    }

    #[test]
    fn only_a_200_or_204_acknowledges_a_write() {
        for status in [200, 204] {
            assert!(
                check_acknowledged(status, AuthKind::ApiKey).is_ok(),
                "{status}"
            );
        }
        for status in [201, 202, 302] {
            assert!(
                check_acknowledged(status, AuthKind::ApiKey).is_err(),
                "{status}"
            );
        }
    }

    #[test]
    fn a_403_on_an_administrator_endpoint_is_the_administrator_requirement() {
        assert_eq!(
            message(check_admin_acknowledged(403, AuthKind::ApiKey).unwrap_err()),
            ADMIN_REQUIRED
        );
    }

    #[test]
    fn the_administrator_requirement_is_its_own_failure_with_the_unauthorized_category() {
        use ito_rs::error::ErrorCategory;
        assert!(matches!(admin_required(), Failure::AdminRequired));
        // A plain 403 is not it: the account may lack library access instead.
        assert!(matches!(
            check_status(403, AuthKind::ApiKey),
            Err(Failure::Rejected(_))
        ));
        assert_eq!(
            Error::from(admin_required()).category(),
            ErrorCategory::Unauthorized
        );
        assert_eq!(message(admin_required()), ADMIN_REQUIRED);
    }

    #[test]
    fn a_failure_displays_the_sentence_the_user_reads() {
        let sentence = |failure: Failure| failure.to_string();
        assert_eq!(sentence(not_configured()), NOT_CONFIGURED);
        assert_eq!(sentence(missing_credentials()), MISSING_CREDENTIALS);
        assert_eq!(sentence(admin_required()), ADMIN_REQUIRED);
        assert_eq!(sentence(unreachable()), UNREACHABLE);
        assert_eq!(sentence(unreadable_response()), UNREADABLE);
        assert_eq!(
            sentence(check_status(503, AuthKind::ApiKey).unwrap_err()),
            "Kavita had a server error (HTTP 503). Try again later."
        );
        assert_eq!(sentence(refused("x.y", "Not this.")), "Not this.");
        // Every one is also a std error that names its cause.
        let boxed: Box<dyn std::error::Error + Send + Sync> =
            Box::new(check_status(404, AuthKind::ApiKey).unwrap_err());
        assert!(boxed.source().is_some());
    }

    #[test]
    fn a_read_that_fails_after_a_write_leaves_the_change_unconfirmed() {
        let unconfirmed = message(unconfirmed_change());
        for failure in [unreachable(), unreadable_response(), admin_required()] {
            assert_eq!(
                message(after_write::<()>(Err(failure)).unwrap_err()),
                unconfirmed
            );
        }
        assert_eq!(after_write(Ok(3)).unwrap(), 3);
    }
}
