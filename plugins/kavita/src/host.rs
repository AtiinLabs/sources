//! The seam between the plugin and the Ito runtime.
//!
//! Everything that reaches outside the wasm module (the stored settings, the secrets the plugin
//! keeps for itself, HTTP and HTML entity decoding) goes through [`Host`]. The rest of the crate
//! is plain Rust, so unit tests drive it with a scripted fake and never need the runtime.

use std::fmt;

use ito_rs::Result;
use ito_rs::html::Node;
use ito_rs::net::{NetResponse, Request};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Delete,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Delete => "DELETE",
        }
    }
}

/// An outgoing request. `ito_rs::net::Request` cannot be inspected, so requests are
/// described here first and only turned into one at the host boundary.
///
/// The URL can carry an API key, the headers a key or a JWT and the body a password, so
/// `Debug` shows the method and the path only.
#[derive(Clone)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl HttpRequest {
    /// The URL's path: no scheme, host, credentials, query or fragment.
    fn path(&self) -> &str {
        let rest = self
            .url
            .split_once("://")
            .map_or(self.url.as_str(), |(_, rest)| rest);
        let tail = &rest[rest.find(['/', '?', '#']).unwrap_or(rest.len())..];
        if tail.starts_with('/') {
            tail.split(['?', '#']).next().unwrap_or_default()
        } else {
            ""
        }
    }
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("path", &self.path())
            .finish_non_exhaustive()
    }
}

/// How the whitespace of a run of text is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextMode {
    /// Runs of whitespace are one space, as in a paragraph.
    Flowing,
    /// Whitespace is kept, as in `<pre>`.
    Preformatted,
}

pub trait Host {
    /// A plugin setting as the user last saved it, or a secret the plugin stored itself with
    /// [`Host::store_secret`]; `None` if neither exists.
    fn get_setting(&self, key: &str) -> Result<Option<String>>;

    /// Keeps a value the plugin obtained itself where the host keeps credentials: out of
    /// backups and logs. It never replaces a secret the user entered under the same key.
    fn store_secret(&self, key: &str, value: &str);

    /// Removes a value stored with [`Host::store_secret`].
    fn forget_secret(&self, key: &str);

    /// Performs the request. A response with an error status is still `Ok`.
    fn send(&self, request: &HttpRequest) -> Result<NetResponse>;

    /// Text from an HTML fragment's character data with its entities (`&amp;`, `&#8217;`,
    /// `&mdash;`) decoded, as Ito's HTML host reads them.
    fn decode_entities(&self, text: &str, mode: TextMode) -> Result<String>;
}

/// The real host: Ito's runtime, reached through `ito-rs`.
#[derive(Debug, Clone, Copy)]
pub struct ItoHost;

impl Host for ItoHost {
    fn get_setting(&self, key: &str) -> Result<Option<String>> {
        ito_rs::defaults::get(key)
    }

    fn store_secret(&self, key: &str, value: &str) {
        ito_rs::defaults::set_secret(key, value);
    }

    fn forget_secret(&self, key: &str) {
        ito_rs::defaults::remove(key);
    }

    fn send(&self, request: &HttpRequest) -> Result<NetResponse> {
        let mut outgoing = Request::new(request.url.as_str(), request.method.as_str());
        for (name, value) in &request.headers {
            outgoing.header(name, value);
        }
        if let Some(body) = &request.body {
            outgoing.body(body);
        }
        outgoing.send()
    }

    fn decode_entities(&self, text: &str, mode: TextMode) -> Result<String> {
        let fragment = match mode {
            TextMode::Preformatted => format!("<pre>{text}</pre>"),
            TextMode::Flowing => format!("<span>{text}</span>"),
        };
        Node::new(fragment.as_bytes()).text()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_never_shows_its_url_query_headers_or_body() {
        let request = HttpRequest {
            method: Method::Post,
            url:
                "https://user:pw@kavita.test/kavita/api/Plugin/authenticate?apiKey=secret-key#frag"
                    .into(),
            headers: vec![
                ("x-api-key".into(), "header-secret".into()),
                ("Authorization".into(), "Bearer jwt-secret".into()),
            ],
            body: Some(br#"{"password":"body-secret"}"#.to_vec()),
        };
        let shown = format!("{request:?} {request:#?}");
        assert!(shown.contains("Post") && shown.contains("/kavita/api/Plugin/authenticate"));
        for secret in [
            "secret-key",
            "header-secret",
            "jwt-secret",
            "body-secret",
            "user:pw",
            "kavita.test",
            "frag",
        ] {
            assert!(!shown.contains(secret), "{secret} leaked in {shown}");
        }
    }

    #[test]
    fn a_url_without_a_path_shows_an_empty_one() {
        let request = HttpRequest {
            method: Method::Get,
            url: "https://kavita.test?apiKey=k/api".into(),
            headers: Vec::new(),
            body: None,
        };
        assert_eq!(request.path(), "");
    }
}
