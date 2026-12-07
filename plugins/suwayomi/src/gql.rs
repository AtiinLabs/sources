//! GraphQL over HTTP: building requests, reading responses, and the retry rules.
//!
//! Every GraphQL error is HTTP 200 with an `errors` array, so a response is read in two steps:
//! errors first (they decide the failure), then the data. Reader queries may reauthenticate
//! or retry one transient failure. Platform mutations use `run_once`: invalidate a rejected
//! credential for the next invocation, but never replay a dispatched mutation.

use std::fmt;

use ito_rs::net::NetResponse;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::auth::{Persist, Session};
use crate::error::{Failure, GraphqlError, Result, check_status, classify_graphql};
use crate::host::{Host, HttpRequest, Method};
use crate::queries::{OpKind, Operation};
use crate::settings::{AuthMode, Config};

/// The largest response body accepted, matching the host's completion sandbox.
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// A response header by case-insensitive name.
pub fn header<'r>(response: &'r NetResponse, name: &str) -> Option<&'r str> {
    response
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// The POST of one GraphQL body (an operation or an array of them).
///
/// # Errors
/// [`Failure::Host`] if the body cannot be encoded.
pub fn graphql_request(
    base: &str,
    body: &Value,
    mut headers: Vec<(String, String)>,
) -> Result<HttpRequest> {
    let body = serde_json::to_vec(body).map_err(|_| {
        Failure::Host(ito_rs::Error::Host(
            "Couldn't encode a request for Suwayomi.".to_owned(),
        ))
    })?;
    headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
    headers.push(("Accept".to_owned(), "application/json".to_owned()));
    Ok(HttpRequest {
        method: Method::Post,
        url: format!("{base}/api/graphql"),
        headers,
        body: Some(body),
    })
}

/// `Ok` when the HTTP exchange itself succeeded.
fn check_http(response: &NetResponse) -> Result<()> {
    // Suwayomi refuses a missing Basic login with a 404 that carries a challenge.
    if response.status == 404 && header(response, "www-authenticate").is_some() {
        return Err(Failure::Unauthorized);
    }
    check_status(response.status)?;
    if response.body.len() > MAX_BODY_BYTES {
        return Err(Failure::Unreadable);
    }
    Ok(())
}

#[derive(Deserialize)]
struct ErrorsOnly {
    errors: Option<Vec<GraphqlError>>,
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

/// The data of a single-operation response.
///
/// # Errors
/// The failure its HTTP status or its first GraphQL error stands for, and
/// [`Failure::Unreadable`] for a body that is not Suwayomi's JSON.
pub fn decode_single<T: DeserializeOwned>(response: &NetResponse) -> Result<T> {
    check_http(response)?;
    let failures: ErrorsOnly =
        serde_json::from_slice(&response.body).map_err(|_| Failure::Unreadable)?;
    if let Some(errors) = failures.errors.filter(|errors| !errors.is_empty()) {
        return Err(classify_graphql(&errors));
    }
    serde_json::from_slice::<Envelope<T>>(&response.body)
        .map(|envelope| envelope.data)
        .map_err(|_| Failure::Unreadable)
}

/// The data of each element of a batch response, in request order. An element that failed is
/// its own `Err`; the others are unaffected.
///
/// # Errors
/// A failure of the whole exchange: its status, a body that is not an array of `expected`
/// elements, or any element being unauthorized (the session, not one element, is at fault).
pub fn decode_batch(response: &NetResponse, expected: usize) -> Result<Vec<Result<Value>>> {
    check_http(response)?;
    let elements: Vec<Value> =
        serde_json::from_slice(&response.body).map_err(|_| Failure::Unreadable)?;
    if elements.len() != expected {
        return Err(Failure::Unreadable);
    }
    let mut results = Vec::with_capacity(expected);
    for element in elements {
        let errors = element
            .get("errors")
            .filter(|errors| errors.as_array().is_some_and(|list| !list.is_empty()))
            .and_then(|errors| serde_json::from_value::<Vec<GraphqlError>>(errors.clone()).ok());
        let result = match errors {
            Some(errors) => Err(classify_graphql(&errors)),
            None => match element {
                Value::Object(mut object) => object.remove("data").ok_or(Failure::Unreadable),
                _ => Err(Failure::Unreadable),
            },
        };
        if matches!(result, Err(Failure::Unauthorized)) {
            return Err(Failure::Unauthorized);
        }
        results.push(result);
    }
    Ok(results)
}

/// Reads a batch element's data as `T`.
///
/// # Errors
/// [`Failure::Unreadable`] when it is not the shape the document selects.
pub fn data_of<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|_| Failure::Unreadable)
}

/// Runs one operation without credentials: the probe, `login` and `refreshToken` are public in
/// every sign-in mode. One attempt, no retry.
///
/// # Errors
/// See [`decode_single`], plus [`Failure::Unreachable`] when the host could not connect.
pub fn anonymous<T: DeserializeOwned>(
    host: &impl Host,
    base: &str,
    operation: &Operation,
) -> Result<T> {
    let request = graphql_request(base, &operation.body(), Vec::new())?;
    let response = host.send(&request)?;
    decode_single(&response)
}

/// A configured connection to one server.
pub struct Client<'h, H: Host> {
    host: &'h H,
    config: Config,
    persist: Persist,
}

impl<H: Host> fmt::Debug for Client<'_, H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("access", &self.config.access.mode())
            .field("persist", &self.persist)
            .finish_non_exhaustive()
    }
}

impl<'h, H: Host> Client<'h, H> {
    /// A client for the saved settings.
    ///
    /// # Errors
    /// [`Failure::NotConfigured`] or [`Failure::MissingCredentials`].
    pub fn connect(host: &'h H) -> Result<Self> {
        Self::bound(host, Persist::Tokens)
    }

    /// A client that stores no token. See [`Persist`].
    ///
    /// # Errors
    /// [`Failure::NotConfigured`] or [`Failure::MissingCredentials`].
    pub fn connect_ephemeral(host: &'h H) -> Result<Self> {
        Self::bound(host, Persist::Nothing)
    }

    fn bound(host: &'h H, persist: Persist) -> Result<Self> {
        let client = Self {
            host,
            config: Config::load(host)?,
            persist,
        };
        client.session().bind_memory();
        Ok(client)
    }

    pub fn host(&self) -> &'h H {
        self.host
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The server's base URL, without a trailing slash.
    pub fn base(&self) -> String {
        self.config.base()
    }

    pub fn session(&self) -> Session<'_, H> {
        Session::new(self.host, &self.config, self.persist)
    }

    /// Runs one operation with the user's credentials.
    ///
    /// # Errors
    /// See [`decode_single`]; [`Failure::RequiresLogin`] when the sign-in mode is none and the
    /// server wants a login.
    pub fn run<T: DeserializeOwned>(&self, operation: &Operation) -> Result<T> {
        let retry = operation.document.kind == OpKind::Query;
        self.exchange(&operation.body(), retry, decode_single::<T>)
    }

    /// Runs operations as one JSON-array POST and returns each one's data. The server answers
    /// an array with an array in request order and isolates each element's errors; it runs
    /// the elements one after another, so this saves round trips, not time.
    ///
    /// # Errors
    /// A failure of the whole exchange; see [`decode_batch`].
    pub fn run_batch(&self, operations: &[Operation]) -> Result<Vec<Result<Value>>> {
        if operations.is_empty() {
            return Ok(Vec::new());
        }
        let retry = operations
            .iter()
            .all(|operation| operation.document.kind == OpKind::Query);
        let body = Value::Array(operations.iter().map(Operation::body).collect());
        self.exchange(&body, retry, |response| {
            decode_batch(response, operations.len())
        })
    }

    /// Runs an operation without credentials. See [`anonymous`].
    ///
    /// # Errors
    /// See [`anonymous`].
    pub fn run_anonymous<T: DeserializeOwned>(&self, operation: &Operation) -> Result<T> {
        anonymous(self.host, &self.base(), operation)
    }

    /// Sends a platform mutation once; partial resolver work must never be replayed.
    pub fn run_once<T: DeserializeOwned>(&self, operation: &Operation) -> Result<T> {
        let request = graphql_request(&self.base(), &operation.body(), self.session().headers()?)?;
        let response = self.host.send(&request)?;
        let value = match decode_single(&response) {
            Err(Failure::Unauthorized) => {
                // Invalidate the stale credential for the next invocation, but do not
                // replay a mutation that might already have run.
                self.session().reject();
                return Err(Failure::Unauthorized);
            }
            result => result?,
        };
        self.session().adopt(&response);
        Ok(value)
    }

    fn exchange<T>(
        &self,
        body: &Value,
        retry: bool,
        decode: impl Fn(&NetResponse) -> Result<T>,
    ) -> Result<T> {
        let session = self.session();
        let base = self.base();
        let (mut reauthenticated, mut retried) = (false, false);
        loop {
            let request = graphql_request(&base, body, session.headers()?)?;
            let attempt = self
                .host
                .send(&request)
                .map_err(Failure::from)
                .and_then(|response| Ok((decode(&response)?, response)));
            match attempt {
                Ok((value, response)) => {
                    session.adopt(&response);
                    return Ok(value);
                }
                Err(Failure::Unauthorized) => {
                    if self.config.access.mode() == AuthMode::None {
                        return Err(Failure::RequiresLogin);
                    }
                    if session.reauthenticates() && !reauthenticated {
                        session.reject();
                        reauthenticated = true;
                    } else {
                        return Err(Failure::Unauthorized);
                    }
                }
                Err(failure) if retry && !retried && failure.is_transient() => retried = true,
                Err(failure) => return Err(failure),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::{DetailData, ProbeData, SourcesData};
    use crate::queries;
    use crate::testing::{FakeHost, GRAPHQL, fixtures, header as request_header, message};
    use serde_json::json;

    fn response(status: i32, body: &str) -> NetResponse {
        NetResponse {
            status,
            headers: Default::default(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn the_data_of_a_response_is_read_after_its_errors() {
        let probe: ProbeData = decode_single(&response(200, fixtures::PROBE)).unwrap();
        assert_eq!(probe.about.version, "v2.4.2373");
    }

    #[test]
    fn a_graphql_error_wins_over_partial_data() {
        let failure =
            decode_single::<DetailData>(&response(200, fixtures::ERR_UPDATE_CHAPTER_MISSING))
                .unwrap_err();
        assert!(matches!(failure, Failure::ChapterNotFound), "{failure:?}");
    }

    #[test]
    fn a_body_that_is_not_json_is_unreadable() {
        for body in ["<html>proxy</html>", "", "null", "[]"] {
            let failure = decode_single::<ProbeData>(&response(200, body)).unwrap_err();
            assert!(matches!(failure, Failure::Unreadable), "{body:?}");
        }
    }

    #[test]
    fn a_body_beyond_the_limit_is_unreadable() {
        let big = format!(
            "{{\"data\":{{\"aboutServer\":{{\"version\":\"{}\"}}}}}}",
            "x".repeat(MAX_BODY_BYTES)
        );
        let failure = decode_single::<ProbeData>(&response(200, &big)).unwrap_err();
        assert!(matches!(failure, Failure::Unreadable));
    }

    #[test]
    fn a_malformed_request_body_is_a_server_error_not_a_parse_failure() {
        let failure = decode_single::<ProbeData>(&response(500, "Server Error")).unwrap_err();
        assert!(matches!(failure, Failure::ServerError { status: 500 }));
    }

    #[test]
    fn a_batch_answers_each_element_in_request_order_and_isolates_errors() {
        let results = decode_batch(&response(200, fixtures::BATCH_MIXED), 3).unwrap();
        assert!(results[0].is_ok());
        assert!(matches!(results[1], Err(Failure::SourceGone)));
        assert!(results[2].is_ok());
    }

    #[test]
    fn a_batch_must_come_back_as_an_array_of_the_right_length() {
        assert!(matches!(
            decode_batch(&response(200, fixtures::PROBE), 1),
            Err(Failure::Unreadable)
        ));
        assert!(matches!(
            decode_batch(&response(200, fixtures::BATCH_MIXED), 2),
            Err(Failure::Unreadable)
        ));
    }

    #[test]
    fn an_unauthorized_element_fails_the_whole_batch() {
        let body = r#"[{"data":{"a":1}},{"errors":[{"message":"Exception while fetching data (/b) : Unauthorized"}]}]"#;
        assert!(matches!(
            decode_batch(&response(200, body), 2),
            Err(Failure::Unauthorized)
        ));
    }

    #[test]
    fn requests_go_to_the_graphql_endpoint_with_json_headers() {
        let host = FakeHost::configured().graphql(&["query Probe"], fixtures::PROBE);
        let client = Client::connect(&host).unwrap();
        let _: ProbeData = client.run(&queries::PROBE.with(json!({}))).unwrap();
        let request = &host.requests()[0];
        assert_eq!(request.url, GRAPHQL);
        assert_eq!(
            request_header(request, "Content-Type"),
            Some("application/json")
        );
        assert_eq!(request_header(request, "Accept"), Some("application/json"));
        assert_eq!(request_header(request, "Authorization"), None);
        assert_eq!(request_header(request, "Cookie"), None);
    }

    #[test]
    fn a_reverse_proxy_prefix_is_kept() {
        let host = FakeHost::new()
            .setting("server_url", "https://example.com/suwayomi/")
            .respond(
                Method::Post,
                "https://example.com/suwayomi/api/graphql",
                &["query Probe"],
                200,
                fixtures::PROBE,
            );
        let client = Client::connect(&host).unwrap();
        let _: ProbeData = client.run(&queries::PROBE.with(json!({}))).unwrap();
    }

    #[test]
    fn a_query_is_sent_again_once_after_a_transport_failure_or_a_5xx() {
        let host = FakeHost::configured()
            .fail(Method::Post, GRAPHQL, &["query Sources"])
            .respond(Method::Post, GRAPHQL, &["query Sources"], 503, "")
            .graphql(&["query Sources"], fixtures::SOURCES);
        // Same route, queued: the first two attempts fail, the third succeeds. One retry only
        // covers one failure, so this fails on the second.
        let client = Client::connect(&host).unwrap();
        let outcome = client.run::<SourcesData>(&queries::SOURCES_ALL.with(json!({})));
        assert!(outcome.is_err());
        assert_eq!(host.requests().len(), 2);

        let host = FakeHost::configured()
            .fail(Method::Post, GRAPHQL, &["query Sources"])
            .graphql(&["query Sources"], fixtures::SOURCES);
        let client = Client::connect(&host).unwrap();
        let sources: SourcesData = client.run(&queries::SOURCES_ALL.with(json!({}))).unwrap();
        assert_eq!(sources.sources.nodes.len(), 3);
        assert_eq!(host.requests().len(), 2);
    }

    #[test]
    fn a_mutation_is_never_sent_twice() {
        let host = FakeHost::configured()
            .fail(Method::Post, GRAPHQL, &["mutation Pages"])
            .graphql(&["mutation Pages"], fixtures::PAGES_LOCAL);
        let client = Client::connect(&host).unwrap();
        let failure = client
            .run::<crate::dto::PagesData>(&queries::PAGES.with(json!({"input": {"chapterId": 1}})))
            .unwrap_err();
        assert!(matches!(failure, Failure::Unreachable));
        assert_eq!(host.requests().len(), 1);
    }

    #[test]
    fn a_server_that_requires_a_login_while_none_is_chosen_says_so() {
        let host = FakeHost::configured().exchange(
            Method::Post,
            GRAPHQL,
            &["query Sources"],
            crate::testing::fixtures::auth::SIMPLE_UNAUTHORIZED,
        );
        let client = Client::connect(&host).unwrap();
        let failure = client
            .run::<SourcesData>(&queries::SOURCES_ALL.with(json!({})))
            .unwrap_err();
        assert_eq!(message(failure), crate::error::REQUIRES_LOGIN);
        assert_eq!(host.requests().len(), 1, "no point in trying again");
    }

    #[test]
    fn a_redirect_is_reported_and_not_followed() {
        let host = FakeHost::new()
            .setting("server_url", "http://suwayomi.test:4567")
            .respond(Method::Post, GRAPHQL, &["query Probe"], 301, "");
        let client = Client::connect(&host).unwrap();
        let failure = client
            .run::<ProbeData>(&queries::PROBE.with(json!({})))
            .unwrap_err();
        assert!(matches!(failure, Failure::Redirected));
        assert_eq!(host.requests().len(), 1);
    }

    #[test]
    fn a_batch_is_one_array_post_in_operation_order() {
        let host = FakeHost::configured().graphql(
            &["query Categories", "query Probe"],
            r#"[{"data":{"categories":{"nodes":[]}}},{"data":{"aboutServer":{"name":"n","version":"v2.4.1"}}}]"#,
        );
        let client = Client::connect(&host).unwrap();
        let results = client
            .run_batch(&[
                queries::CATEGORIES.with(json!({})),
                queries::PROBE.with(json!({})),
            ])
            .unwrap();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(Result::is_ok));
        let body = &host.graphql_bodies()[0];
        let names: Vec<&str> = body
            .as_array()
            .expect("an array body")
            .iter()
            .map(|operation| operation["query"].as_str().unwrap_or_default())
            .collect();
        assert!(names[0].starts_with("query Categories") && names[1].starts_with("query Probe"));
        assert_eq!(host.requests().len(), 1);
    }
}
