//! Errors the user can act on.
//!
//! Every message is a full sentence that says what to do and carries the category Ito acts on:
//! missing settings and rejected credentials offer the plugin's settings. A message carries an
//! HTTP status at most, never a response body, a header, a URL or a credential.
//!
//! Inside the plugin a problem is a [`Failure`], so a caller can tell a rejected sign-in from a
//! missing title without reading a sentence. It becomes an [`Error`] at the boundary (`?` in a
//! function that returns `ito_rs::Result` converts it).

use ito_rs::Error;

pub const NOT_CONFIGURED: &str = "Add your Suwayomi server URL in the Suwayomi plugin settings.";
pub const MISSING_CREDENTIALS: &str =
    "Add your Suwayomi username and password in the plugin settings.";
pub const LOGIN_REJECTED: &str = "Suwayomi rejected the username or password.";
pub const DENIED: &str =
    "Suwayomi denied access. Check the sign-in mode and credentials in settings.";
pub const REQUIRES_LOGIN: &str =
    "This server now requires a login. Choose the sign-in mode in settings.";
pub const UNREACHABLE: &str =
    "Couldn't connect to Suwayomi. Check the server URL and that the server is running.";
pub const REDIRECTED: &str =
    "Suwayomi redirected the request. Enter the address it redirects to in the plugin settings.";
pub const HTTP_NOT_FOUND: &str = "Suwayomi couldn't find that. Check the server URL.";
pub const TITLE_NOT_FOUND: &str = "That title isn't on this Suwayomi server.";
pub const CHAPTER_NOT_FOUND: &str = "Suwayomi couldn't find that chapter.";
pub const SOURCE_GONE: &str = "That source is no longer installed on the server.";
pub const UNSUPPORTED_VERSION: &str = "This Suwayomi version isn't supported. Update the server.";
pub const FILTERS_CHANGED: &str = "This source's filters changed. Reopen Search to refresh them.";
pub const UNREADABLE: &str =
    "Suwayomi sent a response Ito couldn't read. Check that the server URL points to Suwayomi.";
pub const IMAGE_PATH: &str =
    "Suwayomi images must be requested with a path that starts with api/v1/.";
pub const INVALID_LINK: &str = "That Suwayomi link isn't valid.";
pub const SOURCE_NOT_PINNED: &str =
    "That source isn't pinned. Pin it in the plugin settings or search somewhere else.";
pub const NOT_MARKED_READ: &str = "Suwayomi didn't mark that chapter as read.";
const GENERIC_REPORT: &str = "Suwayomi reported an error.";

/// The longest GraphQL error line shown to the user, in characters.
const MAX_REPORTED_CHARS: usize = 200;

pub type Result<T, E = Failure> = std::result::Result<T, E>;

/// Why an operation failed.
#[derive(Debug)]
pub enum Failure {
    /// No usable server URL.
    NotConfigured,
    /// A sign-in mode that needs a username and password has none.
    MissingCredentials,
    /// The server refused the username or password.
    LoginRejected,
    /// The server refused the credentials, or refused an unauthenticated request.
    Unauthorized,
    /// The sign-in mode is "none" but the server asked for a login.
    RequiresLogin,
    /// The host could not reach the server at all.
    Unreachable,
    /// The server answered with a redirect, which the plugin never follows.
    Redirected,
    /// The server answered with a 5xx status.
    ServerError { status: i32 },
    /// A 404 on an endpoint that is not an authentication challenge.
    HttpNotFound,
    /// The title does not exist on this server.
    TitleNotFound,
    /// The chapter does not exist on this server.
    ChapterNotFound,
    /// The source is not installed on this server.
    SourceGone,
    /// The server rejected a document, so it runs a version this plugin does not know.
    UnsupportedVersion,
    /// The source's filters no longer match the search form.
    FiltersChanged,
    /// The response was not the JSON Suwayomi documents.
    Unreadable,
    /// An image locator outside the two shapes the plugin hands out.
    InvalidImagePath,
    /// A key or listing id the plugin never produced.
    InvalidLink,
    /// A source that is not among the pinned ones.
    SourceNotPinned,
    /// The server answered a request with an unexpected status.
    UnexpectedStatus { status: i32 },
    /// A GraphQL error no other rule matched: its first line, already made safe to show.
    Reported(String),
    /// A mutation the server acknowledged without applying it.
    NotApplied(&'static str),
    /// Anything the host or the SDK reported.
    Host(Error),
}

impl Failure {
    /// Whether one more attempt can plausibly succeed: the request never reached the server,
    /// or the server failed on its own.
    pub fn is_transient(&self) -> bool {
        matches!(self, Failure::Unreachable | Failure::ServerError { .. })
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match error {
            // The host's own text can name the address it tried, so it is dropped.
            Error::Net(_) => Failure::Unreachable,
            other => Failure::Host(other),
        }
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::NotConfigured => Error::NeedsSetup(NOT_CONFIGURED.to_owned()),
            Failure::MissingCredentials => Error::NeedsSetup(MISSING_CREDENTIALS.to_owned()),
            Failure::LoginRejected => Error::Unauthorized(LOGIN_REJECTED.to_owned()),
            Failure::Unauthorized => Error::Unauthorized(DENIED.to_owned()),
            Failure::RequiresLogin => Error::Unauthorized(REQUIRES_LOGIN.to_owned()),
            Failure::Unreachable => Error::Net(UNREACHABLE.to_owned()),
            Failure::Redirected => Error::Host(REDIRECTED.to_owned()),
            Failure::ServerError { status } => Error::Server(format!(
                "Suwayomi had a server error (HTTP {status}). Try again later."
            )),
            Failure::HttpNotFound => Error::NotFound(HTTP_NOT_FOUND.to_owned()),
            Failure::TitleNotFound => Error::NotFound(TITLE_NOT_FOUND.to_owned()),
            Failure::ChapterNotFound => Error::NotFound(CHAPTER_NOT_FOUND.to_owned()),
            Failure::SourceGone => Error::NotFound(SOURCE_GONE.to_owned()),
            Failure::UnsupportedVersion => Error::Host(UNSUPPORTED_VERSION.to_owned()),
            Failure::FiltersChanged => Error::Host(FILTERS_CHANGED.to_owned()),
            Failure::Unreadable => Error::Host(UNREADABLE.to_owned()),
            Failure::InvalidImagePath => Error::Host(IMAGE_PATH.to_owned()),
            Failure::InvalidLink => Error::Host(INVALID_LINK.to_owned()),
            Failure::SourceNotPinned => Error::Host(SOURCE_NOT_PINNED.to_owned()),
            Failure::UnexpectedStatus { status } => Error::Host(format!(
                "Suwayomi returned an unexpected response (HTTP {status})."
            )),
            Failure::Reported(line) => Error::Host(line),
            Failure::NotApplied(message) => Error::Host(message.to_owned()),
            Failure::Host(error) => error,
        }
    }
}

/// One GraphQL error as Suwayomi sends it.
#[derive(Debug, serde::Deserialize)]
pub struct GraphqlError {
    pub message: String,
    #[serde(default)]
    pub path: Vec<serde_json::Value>,
}

/// The failure the first GraphQL error stands for.
///
/// Suwayomi sends `<first line>\r\n\r\n<exception class>: <message>\n\tat <frame>…`. Only the
/// first line and the exception class are read: a stack frame can name any class, and a
/// source's own error text can say anything. Anything shown to the user is the first line.
pub fn classify_graphql(errors: &[GraphqlError]) -> Failure {
    let Some(first) = errors.first() else {
        return Failure::Unreadable;
    };
    let line = first_line(&first.message);
    let class = exception_class(&first.message);
    let field = first.path.first().and_then(serde_json::Value::as_str);
    // A resolver failure with no message of its own, whose class says what went wrong.
    let bare = line.ends_with(" : null");

    if says_unauthorized(line) {
        Failure::Unauthorized
    } else if line.contains("Incorrect username or password") {
        Failure::LoginRejected
    } else if line.contains("declared as a non null type") {
        match field {
            Some("chapter") => Failure::ChapterNotFound,
            Some("source") => Failure::SourceGone,
            _ => Failure::TitleNotFound,
        }
    } else if line.contains("Collection is empty") {
        Failure::ChapterNotFound
    } else if bare
        && field == Some("fetchSourceManga")
        && class == Some("java.lang.NullPointerException")
    {
        Failure::SourceGone
    } else if (bare
        && field == Some("fetchSourceManga")
        && matches!(
            class,
            Some(
                "java.lang.ArrayIndexOutOfBoundsException" | "java.lang.IndexOutOfBoundsException"
            )
        ))
        || (line.contains("Expected ") && line.contains(" state change"))
        || line.contains("Expected group change")
    {
        Failure::FiltersChanged
    } else if line.starts_with("Validation error") {
        Failure::UnsupportedVersion
    } else {
        Failure::Reported(shown_line(line))
    }
}

/// The class on the line after the first paragraph of a message, if there is one.
fn exception_class(message: &str) -> Option<&str> {
    let (_, rest) = message.split_once("\r\n\r\n")?;
    let line = rest.split(['\r', '\n']).next()?;
    let class = line.split(':').next()?.trim();
    (!class.is_empty() && !class.contains(' ')).then_some(class)
}

/// Whether the message, after the resolver's `Exception while fetching data (/field) : `
/// prefix, is the server's own `Unauthorized`.
fn says_unauthorized(line: &str) -> bool {
    let text = line.split_once(" : ").map_or(line, |(_, rest)| rest);
    text.starts_with("Unauthorized")
}

/// The first line of a GraphQL message.
fn first_line(message: &str) -> &str {
    message.split(['\r', '\n']).next().unwrap_or_default()
}

/// A first line fit to show: without the resolver prefix, truncated, and never carrying an
/// address.
fn shown_line(line: &str) -> String {
    let text = line.split_once(" : ").map_or(line, |(_, rest)| rest).trim();
    if text.is_empty() || text.contains("http") || text.contains("://") {
        return GENERIC_REPORT.to_owned();
    }
    text.chars().take(MAX_REPORTED_CHARS).collect()
}

/// `Ok` for a 2xx status, otherwise the failure for that status.
///
/// A request that never reached the server comes back from `send` as an error, not a status,
/// so a 5xx here is the server's own. The 404 with which Suwayomi refuses a missing Basic
/// login is told apart by its `WWW-Authenticate` header, which [`crate::gql`] checks first.
///
/// # Errors
/// The [`Failure`] the status stands for.
pub fn check_status(status: i32) -> Result<()> {
    match status {
        200..=299 => Ok(()),
        300..=399 => Err(Failure::Redirected),
        401 => Err(Failure::Unauthorized),
        404 => Err(Failure::HttpNotFound),
        500..=599 => Err(Failure::ServerError { status }),
        _ => Err(Failure::UnexpectedStatus { status }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{fixtures, message};
    use serde_json::Value;

    fn errors_of(fixture: &str) -> Vec<GraphqlError> {
        let value: Value = serde_json::from_str(fixture).unwrap();
        serde_json::from_value(value["errors"].clone()).unwrap()
    }

    fn sentence(failure: Failure) -> String {
        message(failure)
    }

    #[test]
    fn captured_server_errors_map_to_their_sentences() {
        let cases: [(&str, &str); 8] = [
            (fixtures::ERR_MANGA_MISSING, TITLE_NOT_FOUND),
            (fixtures::ERR_CHAPTER_MISSING, CHAPTER_NOT_FOUND),
            (fixtures::ERR_UPDATE_CHAPTER_MISSING, CHAPTER_NOT_FOUND),
            (fixtures::ERR_PAGES_MISSING, CHAPTER_NOT_FOUND),
            (fixtures::ERR_UNKNOWN_SOURCE, SOURCE_GONE),
            (fixtures::ERR_FILTER_POSITION, FILTERS_CHANGED),
            (fixtures::ERR_FILTER_KIND, FILTERS_CHANGED),
            (fixtures::ERR_VALIDATION, UNSUPPORTED_VERSION),
        ];
        for (fixture, expected) in cases {
            assert_eq!(
                sentence(classify_graphql(&errors_of(fixture))),
                expected,
                "{}",
                &fixture[..fixture.len().min(90)]
            );
        }
    }

    #[test]
    fn a_stack_frame_or_a_sources_own_text_cannot_pick_a_classification() {
        let error = |message: &str| {
            [GraphqlError {
                message: message.to_owned(),
                path: vec![serde_json::json!("fetchSourceManga")],
            }]
        };
        // The class appears only in a frame.
        let in_frame = error(
            "Exception while fetching data (/fetchSourceManga) : null\r\n\r\njava.lang.IllegalStateException\n\tat a.b.C(C.kt:1)\nat java.lang.NullPointerException",
        );
        assert!(matches!(classify_graphql(&in_frame), Failure::Reported(_)));
        // A source's message that names an exception class is its own text.
        let own_text = error(
            "Exception while fetching data (/fetchSourceManga) : ArrayIndexOutOfBoundsException while parsing\r\n\r\njava.io.IOException: x\n\tat a.b.C(C.kt:1)",
        );
        assert!(matches!(classify_graphql(&own_text), Failure::Reported(_)));
        // The same class with a bare first line is what the server sends for a missing source.
        let missing = error(
            "Exception while fetching data (/fetchSourceManga) : null\r\n\r\njava.lang.NullPointerException\n\tat a.b.C(C.kt:1)",
        );
        assert!(matches!(classify_graphql(&missing), Failure::SourceGone));
        // Another field is never a missing source.
        let other_field = [GraphqlError {
            message: missing[0].message.clone(),
            path: vec![serde_json::json!("pages")],
        }];
        assert!(matches!(
            classify_graphql(&other_field),
            Failure::Reported(_)
        ));
    }

    #[test]
    fn unauthorized_and_login_errors_are_recognised() {
        let unauthorized = [GraphqlError {
            message: "Exception while fetching data (/settings) : Unauthorized\r\n\r\nx".into(),
            path: vec![],
        }];
        assert!(matches!(
            classify_graphql(&unauthorized),
            Failure::Unauthorized
        ));
        let login = [GraphqlError {
            message:
                "Exception while fetching data (/login) : Incorrect username or password.\r\n\r\nx"
                    .into(),
            path: vec![],
        }];
        assert!(matches!(classify_graphql(&login), Failure::LoginRejected));
    }

    #[test]
    fn a_sources_own_message_that_mentions_unauthorized_is_not_a_session_problem() {
        let source = [GraphqlError {
            message: "Exception while fetching data (/fetchSourceManga) : HTTP error 401: Unauthorized\r\n\r\nx"
                .into(),
            path: vec![],
        }];
        assert!(matches!(classify_graphql(&source), Failure::Reported(_)));
    }

    #[test]
    fn an_unclassified_message_shows_its_first_line_without_resolver_prefix() {
        let other = [GraphqlError {
            message: "Exception while fetching data (/x) : Something odd happened.\r\n\r\nat a.b.C"
                .into(),
            path: vec![],
        }];
        assert_eq!(
            sentence(classify_graphql(&other)),
            "Something odd happened."
        );
    }

    #[test]
    fn a_message_with_an_address_is_replaced_by_a_generic_sentence() {
        let leaking = [GraphqlError {
            message: "Exception while fetching data (/x) : failed to reach https://internal.example/a?token=1"
                .into(),
            path: vec![],
        }];
        let shown = sentence(classify_graphql(&leaking));
        assert_eq!(shown, GENERIC_REPORT);
    }

    #[test]
    fn a_long_message_is_truncated() {
        let long = [GraphqlError {
            message: format!("Exception while fetching data (/x) : {}", "a".repeat(500)),
            path: vec![],
        }];
        assert_eq!(sentence(classify_graphql(&long)).chars().count(), 200);
    }

    #[test]
    fn statuses_map_to_failures() {
        assert!(check_status(200).is_ok());
        assert!(matches!(check_status(303), Err(Failure::Redirected)));
        assert!(matches!(check_status(401), Err(Failure::Unauthorized)));
        assert!(matches!(check_status(404), Err(Failure::HttpNotFound)));
        assert!(matches!(
            check_status(502),
            Err(Failure::ServerError { status: 502 })
        ));
        assert!(matches!(
            check_status(418),
            Err(Failure::UnexpectedStatus { status: 418 })
        ));
    }

    #[test]
    fn each_failure_keeps_the_category_ito_acts_on() {
        use ito_rs::error::ErrorCategory as C;
        let cases: Vec<(Failure, C)> = vec![
            (Failure::NotConfigured, C::NeedsSetup),
            (Failure::MissingCredentials, C::NeedsSetup),
            (Failure::LoginRejected, C::Unauthorized),
            (Failure::Unauthorized, C::Unauthorized),
            (Failure::RequiresLogin, C::Unauthorized),
            (Failure::Unreachable, C::Network),
            (Failure::ServerError { status: 500 }, C::Server),
            (Failure::HttpNotFound, C::NotFound),
            (Failure::TitleNotFound, C::NotFound),
            (Failure::Redirected, C::Other),
            (Failure::Unreadable, C::Other),
        ];
        for (failure, category) in cases {
            let label = format!("{failure:?}");
            assert_eq!(Error::from(failure).category(), category, "{label}");
        }
    }

    #[test]
    fn a_host_transport_error_never_echoes_the_hosts_text() {
        let failure = Failure::from(Error::Net("could not reach http://10.0.0.5:4567".into()));
        assert_eq!(sentence(failure), UNREACHABLE);
    }
}
