//! The seam between the plugin and the Ito runtime.
//!
//! Everything that reaches outside the wasm module (stored settings and tokens, languages,
//! HTTP, and the in-memory session) goes through [`Host`]. The rest of the crate is plain Rust,
//! so unit tests drive it with a scripted fake and never need the runtime.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;

use ito_rs::net::{NetResponse, Request};
use ito_rs::net_v3::{
    AllowanceV3, FEATURE_NET_V3, NetFailureV3, NetResponseV3, RedirectV3, RequestPolicyV3,
};
use ito_rs::{Error, Result, protected};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
        }
    }
}

/// An outgoing request. `ito_rs::net::Request` cannot be inspected, so requests are described
/// here first and only turned into one at the host boundary.
#[derive(Clone)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

// A request can carry a cookie, a token or a password, so it never prints.
impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("headers", &self.headers.len())
            .finish_non_exhaustive()
    }
}

/// What the plugin remembers between calls inside one wasm instance and never writes down.
#[derive(Default)]
pub struct SessionMemory {
    /// Host wall-clock deadline for a checked cookie or access token.
    pub auth_valid_until_ms: i64,
    /// The `ui_login` access token, mirrored in the atomic secret envelope.
    pub access_token: Option<String>,
    /// The `simple_login` session cookie value.
    pub session_cookie: Option<String>,
    /// The server refused the stored session cookie, so the next request signs in again
    /// instead of reading it back from storage.
    pub cookie_rejected: bool,
    /// A digest of the credentials the server refused, so a wrong saved password is not tried
    /// again on every request.
    pub rejected_credentials: Option<String>,
    /// The identity (server, mode, user) the two credentials above were minted for.
    pub identity: Option<String>,
    /// Global search: the page at which a source ran out of results for a query. Keyed by
    /// source id and the query text (empty for a browse).
    pub ended: HashMap<(String, String), i32>,
    /// Filter controls last served in the search form, with their default values, so a search
    /// whose filters are all at their defaults needs no extra request.
    pub filter_defaults: HashMap<String, String>,
}

impl fmt::Debug for SessionMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionMemory")
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "session_cookie",
                &self.session_cookie.as_ref().map(|_| "<redacted>"),
            )
            .field("ended", &self.ended.len())
            .finish_non_exhaustive()
    }
}

pub trait Host {
    /// UTC Unix milliseconds supplied by the host, including frozen clocks in tests.
    fn now_ms(&self) -> i64;

    /// A setting, secret or stored token as the plugin should see it (user secret, then token,
    /// then saved value), or `None` if there is none.
    ///
    /// # Errors
    /// A failure of the host to read the setting.
    fn get_setting(&self, key: &str) -> Result<Option<String>>;

    /// Stores a credential the plugin obtained itself. Best effort: a host that discards
    /// writes (the completion and diagnostic sandboxes) loses it, and the plugin signs in
    /// again next time.
    fn set_secret(&self, key: &str, value: &str);

    /// Removes a credential the plugin stored. A secret the user entered is not affected.
    fn remove_secret(&self, key: &str);

    /// The user's preferred languages, most preferred first.
    fn preferred_languages(&self) -> Vec<String>;

    /// Performs the request without following redirects. A response with an error status is
    /// still `Ok`.
    ///
    /// # Errors
    /// `Error::Net` for a request that never reached the server.
    fn send(&self, request: &HttpRequest) -> Result<NetResponse>;

    /// Runs `f` on the in-memory session.
    fn with_memory<R>(&self, f: impl FnOnce(&mut SessionMemory) -> R) -> R;
}

/// The policy of every request: redirects are refused, so a login's 303 and its `Set-Cookie`
/// are visible, and nothing is retried by the host (POST requests cannot be).
fn policy() -> RequestPolicyV3 {
    RequestPolicyV3::new(
        RedirectV3::Refuse,
        0,
        AllowanceV3 {
            transmissions: 1,
            rate_limit_retries: 0,
            challenge_recoveries: 0,
        },
    )
}

/// A v3 response as a plain one.
///
/// # Errors
/// `Error::Net` when the host reports that no response was received. The host's failure code
/// stays out of the text.
fn plain_response(response: NetResponseV3) -> Result<NetResponse> {
    if let Some(failure) = response.failure {
        let reason = match failure {
            NetFailureV3::TimedOut => "the request timed out",
            NetFailureV3::Cancelled => "the request was cancelled",
            _ => "the request failed",
        };
        return Err(Error::Net(reason.to_owned()));
    }
    Ok(NetResponse {
        status: response.status,
        headers: response.headers,
        body: response.body,
    })
}

thread_local! {
    static MEMORY: RefCell<SessionMemory> = RefCell::new(SessionMemory::default());
    static NET_V3: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether the host serves `net_v3`. Asked once per wasm instance. The completion and
/// diagnostic sandboxes do not, and the plugin then falls back to the original `fetch`, which
/// those sandboxes also keep from following redirects.
fn net_v3_available() -> bool {
    NET_V3.with(|cached| {
        cached.get().unwrap_or_else(|| {
            let available = protected::features()
                .is_ok_and(|features| features.iter().any(|name| name == FEATURE_NET_V3));
            cached.set(Some(available));
            available
        })
    })
}

/// The real host: Ito's runtime, reached through `ito-rs`.
#[derive(Debug, Clone, Copy)]
pub struct ItoHost;

impl Host for ItoHost {
    fn now_ms(&self) -> i64 {
        ito_rs::clock::now_ms()
    }

    fn get_setting(&self, key: &str) -> Result<Option<String>> {
        ito_rs::defaults::get(key)
    }

    fn set_secret(&self, key: &str, value: &str) {
        ito_rs::defaults::set_secret(key, value);
    }

    fn remove_secret(&self, key: &str) {
        ito_rs::defaults::remove(key);
    }

    fn preferred_languages(&self) -> Vec<String> {
        ito_rs::env::get_preferred_languages().unwrap_or_default()
    }

    fn send(&self, request: &HttpRequest) -> Result<NetResponse> {
        let mut outgoing = Request::new(request.url.as_str(), request.method.as_str());
        for (name, value) in &request.headers {
            outgoing.header(name, value);
        }
        if let Some(body) = &request.body {
            outgoing.body(body);
        }
        if net_v3_available() {
            plain_response(outgoing.send_profiled(policy())?)
        } else {
            outgoing.send()
        }
    }

    fn with_memory<R>(&self, f: impl FnOnce(&mut SessionMemory) -> R) -> R {
        MEMORY.with(|memory| f(&mut memory.borrow_mut()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::net_v3::MetaV3;

    fn response(status: i32, failure: Option<NetFailureV3>) -> NetResponseV3 {
        NetResponseV3 {
            status,
            headers: HashMap::from([("Location".to_owned(), "/".to_owned())]),
            body: b"body".to_vec(),
            final_url: if failure.is_some() {
                String::new()
            } else {
                "http://suwayomi.test/".to_owned()
            },
            meta: MetaV3 {
                transmissions: 1,
                rate_limit_retries_used: 0,
                challenge_recoveries_used: 0,
                redirects: 0,
                queue_wait_ms: 0,
            },
            failure,
        }
    }

    #[test]
    fn every_request_refuses_redirects_and_is_sent_once() {
        let policy = policy();
        policy.validate().expect("the host accepts the policy");
        assert_eq!(policy.redirect, RedirectV3::Refuse);
        assert_eq!(policy.allowance.transmissions, 1);
        assert_eq!(policy.allowance.rate_limit_retries, 0);
        assert_eq!(policy.allowance.challenge_recoveries, 0);
        assert!(policy.pacing.is_none());
        assert!(policy.initiator.is_none());
    }

    #[test]
    fn a_redirect_is_returned_to_the_caller_with_its_headers() {
        let plain = plain_response(response(303, None)).unwrap();
        assert_eq!(plain.status, 303);
        assert_eq!(plain.headers.get("Location").map(String::as_str), Some("/"));
        assert_eq!(plain.body, b"body");
    }

    #[test]
    fn a_host_failure_is_a_network_error_without_the_hosts_detail() {
        for failure in [
            NetFailureV3::Network,
            NetFailureV3::TimedOut,
            NetFailureV3::Cancelled,
            NetFailureV3::RedirectRefused,
        ] {
            let error = plain_response(response(0, Some(failure))).unwrap_err();
            assert!(matches!(error, Error::Net(_)), "{failure:?}");
        }
    }

    #[test]
    fn a_request_never_prints_its_headers_or_body() {
        let request = HttpRequest {
            method: Method::Post,
            url: "http://x.test/api/graphql".into(),
            headers: vec![("Authorization".into(), "Bearer secret-token".into())],
            body: Some(b"password=hunter2".to_vec()),
        };
        let printed = format!("{request:?}");
        assert!(!printed.contains("secret-token"), "{printed}");
        assert!(!printed.contains("hunter2"), "{printed}");
        assert!(!printed.contains("x.test"), "{printed}");
    }

    #[test]
    fn session_memory_never_prints_a_credential() {
        let memory = SessionMemory {
            access_token: Some("secret-access".into()),
            session_cookie: Some("secret-cookie".into()),
            ..SessionMemory::default()
        };
        let printed = format!("{memory:?}");
        assert!(!printed.contains("secret"), "{printed}");
    }
}
