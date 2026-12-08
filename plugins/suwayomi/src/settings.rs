//! The plugin's settings: what the user configures in Ito, and how it becomes a [`Config`].
//!
//! Settings are read from the host on every call (see [`Config::load`]) and nothing is cached,
//! so a change in the settings screen applies to the very next request. The settings form is
//! static: it never touches the network, because Ito rebuilds it on every edit.

use std::fmt;

use ito_rs::controls::{
    ChoiceOption, Control, ControlKind, ControlSection, ControlValues, OptionSource, SettingsForm,
    TextControl,
};
use ito_rs::models::SettingIssue;

use crate::error::{Failure, Result};
use crate::host::Host;
use crate::keys::SourceId;

pub const SERVER_URL: &str = "server_url";
pub const AUTH_MODE: &str = "auth_mode";
pub const USERNAME: &str = "username";
pub const PASSWORD: &str = "password";
pub const LANGUAGES: &str = "languages";
pub const PINNED_SOURCES: &str = "pinned_sources";
pub const SHOW_NSFW: &str = "show_nsfw";
pub const PAGE_FORMAT: &str = "page_format";
pub const CHAPTER_REFRESH: &str = "chapter_refresh";

/// Option catalog of source languages.
pub const CATALOG_LANGUAGES: &str = "languages";
/// Option catalog of installed sources.
pub const CATALOG_SOURCES: &str = "sources";

/// How many sources can be pinned. Each pinned source adds a search scope and a section of
/// filter controls, and the search form has a fixed budget.
pub const MAX_PINNED: usize = 8;

/// The pseudo-language of the Local source.
pub const LOCAL_LANGUAGE: &str = "localsourcelang";

/// How the server asks for credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    None,
    BasicAuth,
    SimpleLogin,
    UiLogin,
}

impl AuthMode {
    pub const ALL: [AuthMode; 4] = [
        AuthMode::None,
        AuthMode::BasicAuth,
        AuthMode::SimpleLogin,
        AuthMode::UiLogin,
    ];

    /// The value stored for the setting.
    pub fn id(self) -> &'static str {
        match self {
            AuthMode::None => "none",
            AuthMode::BasicAuth => "basic_auth",
            AuthMode::SimpleLogin => "simple_login",
            AuthMode::UiLogin => "ui_login",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.id() == id)
    }

    /// The name shown to the user.
    pub fn label(self) -> &'static str {
        match self {
            AuthMode::None => "None",
            AuthMode::BasicAuth => "Basic authentication",
            AuthMode::SimpleLogin => "Simple login",
            AuthMode::UiLogin => "UI login",
        }
    }

    /// The mode as the server's `settings { authMode }` reports it.
    pub fn from_server(name: &str) -> Option<Self> {
        match name {
            "NONE" => Some(AuthMode::None),
            "BASIC_AUTH" => Some(AuthMode::BasicAuth),
            "SIMPLE_LOGIN" => Some(AuthMode::SimpleLogin),
            "UI_LOGIN" => Some(AuthMode::UiLogin),
            _ => None,
        }
    }

    fn needs_credentials(self) -> bool {
        self != AuthMode::None
    }
}

/// Which format `fetchChapterPages` asks the server to convert pages to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageFormat {
    Original,
    Jpeg,
    Webp,
}

impl PageFormat {
    fn id(self) -> &'static str {
        match self {
            PageFormat::Original => "original",
            PageFormat::Jpeg => "jpeg",
            PageFormat::Webp => "webp",
        }
    }

    fn from_id(id: &str) -> Self {
        match id {
            "jpeg" => PageFormat::Jpeg,
            "webp" => PageFormat::Webp,
            _ => PageFormat::Original,
        }
    }

    /// The MIME type the server converts to, or `None` to keep the original.
    pub fn mime(self) -> Option<&'static str> {
        match self {
            PageFormat::Original => None,
            PageFormat::Jpeg => Some("image/jpeg"),
            PageFormat::Webp => Some("image/webp"),
        }
    }
}

/// How old a title's chapter list may get before Ito asks the source again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshPolicy {
    Always,
    Hour,
    SixHours,
    Day,
    Never,
}

impl RefreshPolicy {
    fn id(self) -> &'static str {
        match self {
            RefreshPolicy::Always => "always",
            RefreshPolicy::Hour => "1h",
            RefreshPolicy::SixHours => "6h",
            RefreshPolicy::Day => "24h",
            RefreshPolicy::Never => "never",
        }
    }

    fn from_id(id: &str) -> Self {
        match id {
            "always" => RefreshPolicy::Always,
            "6h" => RefreshPolicy::SixHours,
            "24h" => RefreshPolicy::Day,
            "never" => RefreshPolicy::Never,
            _ => RefreshPolicy::Hour,
        }
    }

    /// The age in seconds beyond which the list is stale, or `None` when age never matters.
    pub fn window_seconds(self) -> Option<i64> {
        match self {
            RefreshPolicy::Always => Some(0),
            RefreshPolicy::Hour => Some(3600),
            RefreshPolicy::SixHours => Some(6 * 3600),
            RefreshPolicy::Day => Some(24 * 3600),
            RefreshPolicy::Never => None,
        }
    }
}

/// A username and password. They print as nothing.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials(<redacted>)")
    }
}

/// How requests prove who is asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    None,
    BasicAuth(Credentials),
    SimpleLogin(Credentials),
    UiLogin(Credentials),
}

impl Access {
    pub fn mode(&self) -> AuthMode {
        match self {
            Access::None => AuthMode::None,
            Access::BasicAuth(_) => AuthMode::BasicAuth,
            Access::SimpleLogin(_) => AuthMode::SimpleLogin,
            Access::UiLogin(_) => AuthMode::UiLogin,
        }
    }

    pub fn credentials(&self) -> Option<&Credentials> {
        match self {
            Access::None => None,
            Access::BasicAuth(credentials)
            | Access::SimpleLogin(credentials)
            | Access::UiLogin(credentials) => Some(credentials),
        }
    }
}

/// What is wrong with a server URL, without repeating it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlProblem {
    Empty,
    Scheme,
    Host,
    Userinfo,
    QueryOrFragment,
    Characters,
}

impl UrlProblem {
    fn sentence(self) -> &'static str {
        match self {
            UrlProblem::Empty => "Enter your Suwayomi server URL.",
            UrlProblem::Scheme => "The server URL must start with http:// or https://.",
            UrlProblem::Host => "The server URL needs a host name.",
            UrlProblem::Userinfo => "Remove the username and password from the server URL.",
            UrlProblem::QueryOrFragment => "Remove the query and fragment from the server URL.",
            UrlProblem::Characters => "The server URL contains characters it can't have.",
        }
    }
}

/// A validated server URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerUrl {
    scheme: Scheme,
    authority: String,
    path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scheme {
    Http,
    Https,
}

impl ServerUrl {
    /// Parses what the user typed: surrounding whitespace and trailing slashes are dropped, as
    /// is a trailing `/api/graphql`, and a reverse-proxy path prefix is kept.
    ///
    /// # Errors
    /// The first [`UrlProblem`] found.
    pub fn parse(raw: &str) -> std::result::Result<Self, UrlProblem> {
        let text = raw.trim();
        if text.is_empty() {
            return Err(UrlProblem::Empty);
        }
        if text.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(UrlProblem::Characters);
        }
        let lower = text.to_ascii_lowercase();
        let (scheme, rest) = if lower.starts_with("https://") {
            (Scheme::Https, &text["https://".len()..])
        } else if lower.starts_with("http://") {
            (Scheme::Http, &text["http://".len()..])
        } else {
            return Err(UrlProblem::Scheme);
        };
        if rest.contains(['?', '#']) {
            return Err(UrlProblem::QueryOrFragment);
        }
        let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
        if authority.contains('@') {
            return Err(UrlProblem::Userinfo);
        }
        let host = host_of(authority);
        if host.is_empty() {
            return Err(UrlProblem::Host);
        }
        let host_ok = host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-[]:".contains(&b));
        let port_ok = authority
            .strip_prefix(host)
            .and_then(|port| port.strip_prefix(':'))
            .is_none_or(|port| {
                (1..=5).contains(&port.len()) && port.bytes().all(|b| b.is_ascii_digit())
            });
        if !host_ok || !port_ok {
            return Err(UrlProblem::Characters);
        }
        let path = format!("/{path}");
        let trimmed = path.trim_end_matches('/');
        let trimmed = trimmed.strip_suffix("/api/graphql").unwrap_or(trimmed);
        let path = trimmed.trim_end_matches('/').to_owned();
        Ok(Self {
            scheme,
            authority: authority.to_owned(),
            path,
        })
    }

    /// `scheme://host[:port][/prefix]`, without a trailing slash.
    pub fn base(&self) -> String {
        format!("{}{}", self.origin(), self.path)
    }

    /// `scheme://host[:port]`, the part Ito's native image fetch is bound to.
    pub fn origin(&self) -> String {
        let scheme = match self.scheme {
            Scheme::Http => "http",
            Scheme::Https => "https",
        };
        format!("{scheme}://{}", self.authority)
    }

    /// `http://` to a host outside the user's own network: credentials would cross the
    /// internet unencrypted.
    pub fn is_plain_http_to_public_host(&self) -> bool {
        self.scheme == Scheme::Http && !is_private_host(host_of(&self.authority))
    }
}

/// The host part of an authority, without its port.
fn host_of(authority: &str) -> &str {
    if authority.starts_with('[') {
        return authority
            .find(']')
            .map_or(authority, |end| &authority[..=end]);
    }
    authority.split(':').next().unwrap_or_default()
}

fn is_private_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    if host == "localhost" || host == "[::1]" || !host.contains('.') && !host.contains(':') {
        return true;
    }
    if [".local", ".lan", ".home", ".internal", ".localdomain"]
        .iter()
        .any(|suffix| host.ends_with(suffix))
    {
        return true;
    }
    if let Some(inner) = host.strip_prefix('[') {
        return inner.starts_with("fc") || inner.starts_with("fd") || inner.starts_with("fe80");
    }
    let octets: Vec<u8> = host
        .split('.')
        .map_while(|part| part.parse::<u8>().ok())
        .collect();
    matches!(
        octets.as_slice(),
        [10 | 127, ..] | [192, 168, ..] | [169, 254, ..] if octets.len() == 4
    ) || matches!(octets.as_slice(), [172, 16..=31, _, _])
}

/// A usable configuration: where the server is, how to authenticate, and the options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub server: ServerUrl,
    pub access: Access,
    /// The languages whose sources the plugin offers.
    pub languages: Vec<String>,
    pub pinned: Vec<SourceId>,
    pub show_nsfw: bool,
    pub page_format: PageFormat,
    pub refresh: RefreshPolicy,
}

impl Config {
    /// Reads the settings from the host.
    ///
    /// # Errors
    /// [`Failure::NotConfigured`] without a usable server URL and
    /// [`Failure::MissingCredentials`] when the sign-in mode needs a username and password
    /// that are not there.
    pub fn load(host: &impl Host) -> Result<Self> {
        let form = form();
        let values =
            ControlValues::settings_with(&form, |key| host.get_setting(key).ok().flatten());

        let server = host
            .get_setting(SERVER_URL)?
            .as_deref()
            .and_then(|raw| ServerUrl::parse(raw).ok())
            .ok_or(Failure::NotConfigured)?;

        let mode = values
            .select(AUTH_MODE)?
            .and_then(AuthMode::from_id)
            .unwrap_or(AuthMode::None);
        let credentials = || -> Result<Credentials> {
            let username = values.text(USERNAME)?.trim().to_owned();
            let password = host.get_setting(PASSWORD)?.unwrap_or_default();
            if username.is_empty() || password.is_empty() {
                return Err(Failure::MissingCredentials);
            }
            Ok(Credentials { username, password })
        };
        let access = match mode {
            AuthMode::None => Access::None,
            AuthMode::BasicAuth => Access::BasicAuth(credentials()?),
            AuthMode::SimpleLogin => Access::SimpleLogin(credentials()?),
            AuthMode::UiLogin => Access::UiLogin(credentials()?),
        };

        let chosen = values.multi_select(LANGUAGES)?;
        let languages = if chosen.is_empty() {
            default_languages(&host.preferred_languages())
        } else {
            chosen.to_vec()
        };
        let pinned = values
            .multi_select(PINNED_SOURCES)?
            .iter()
            .filter_map(|id| SourceId::parse(id))
            .collect();

        Ok(Self {
            server,
            access,
            languages,
            pinned,
            show_nsfw: values.toggle(SHOW_NSFW)?,
            page_format: PageFormat::from_id(values.select(PAGE_FORMAT)?.unwrap_or_default()),
            refresh: RefreshPolicy::from_id(values.select(CHAPTER_REFRESH)?.unwrap_or_default()),
        })
    }

    pub fn base(&self) -> String {
        self.server.base()
    }

    /// Identifies the account the stored credentials were minted for.
    pub fn identity(&self) -> String {
        let username = self
            .access
            .credentials()
            .map_or("", |credentials| credentials.username.as_str());
        crate::keys::identity_digest(&[&self.server.base(), self.access.mode().id(), username])
    }
}

/// The languages offered when the user chose none: the preferred ones (each also by its base
/// language, so `pt-BR` offers `pt`), the multi-language sources and the Local source.
pub fn default_languages(preferred: &[String]) -> Vec<String> {
    let mut languages: Vec<String> = Vec::new();
    let mut push = |code: &str| {
        if !code.is_empty() && !languages.iter().any(|known| known == code) {
            languages.push(code.to_owned());
        }
    };
    for code in preferred {
        push(code);
        if let Some((base, _)) = code.split_once(['-', '_']) {
            push(base);
        }
    }
    push("all");
    push(LOCAL_LANGUAGE);
    languages
}

fn url_control() -> Control {
    let mut control = Control::text(SERVER_URL, "Server URL", "");
    control.summary = Some(
        "The address of your Suwayomi server, for example http://192.168.1.20:4567. \
         A reverse-proxy path is kept."
            .to_owned(),
    );
    if let ControlKind::Text(text) = &mut control.kind {
        text.flags = TextControl::URL;
        text.placeholder = Some("https://suwayomi.example.com".to_owned());
    }
    control
}

fn mode_control() -> Control {
    let options = AuthMode::ALL
        .into_iter()
        .map(|mode| ChoiceOption::new(mode.id(), mode.label()))
        .collect();
    let mut control = Control::select(
        AUTH_MODE,
        "Sign-in mode",
        OptionSource::inline(options),
        Some(AuthMode::None.id().to_owned()),
    );
    control.summary = Some("Choose the mode the server is set to (its AUTH_MODE).".to_owned());
    control
}

fn when_signing_in(control: Control) -> Control {
    let modes = AuthMode::ALL
        .into_iter()
        .filter(|mode| mode.needs_credentials())
        .map(|mode| mode.id().to_owned())
        .collect();
    control.visible_when(AUTH_MODE, modes)
}

fn choices(options: &[(&str, &str)]) -> OptionSource {
    OptionSource::inline(
        options
            .iter()
            .map(|(value, label)| ChoiceOption::new(*value, *label))
            .collect(),
    )
}

/// The settings screen Ito shows for this plugin.
pub fn form() -> SettingsForm {
    let connection = ControlSection::new("connection", "Connection")
        .control(url_control())
        .control(mode_control())
        .control(when_signing_in(Control::text(USERNAME, "Username", "")))
        .control(when_signing_in(Control::secret(PASSWORD, "Password")));

    let mut languages = Control::multi_select(
        LANGUAGES,
        "Source languages",
        OptionSource::searchable_catalog(CATALOG_LANGUAGES),
        Vec::new(),
    );
    languages.summary = Some(
        "Which languages' sources to offer. Leave empty to use your preferred languages."
            .to_owned(),
    );
    let mut pinned = Control::multi_select(
        PINNED_SOURCES,
        "Pinned sources",
        OptionSource::searchable_catalog(CATALOG_SOURCES),
        Vec::new(),
    );
    pinned.summary = Some(
        "Up to 8 sources to browse and search. Each one adds a place to search and its own \
         filters. Searching several at once adds titles to the server's database."
            .to_owned(),
    );
    if let ControlKind::MultiSelect(select) = &mut pinned.kind {
        select.max_selected = Some(u32::try_from(MAX_PINNED).unwrap_or(u32::MAX));
    }
    let mut nsfw = Control::toggle(SHOW_NSFW, "Show adult sources", false);
    nsfw.summary = Some("Include sources the server marks as adult-only.".to_owned());
    let sources = ControlSection::new("sources", "Sources")
        .control(languages)
        .control(pinned)
        .control(nsfw);

    let mut format = Control::select(
        PAGE_FORMAT,
        "Page image format",
        choices(&[
            (PageFormat::Original.id(), "Original"),
            (PageFormat::Jpeg.id(), "JPEG"),
            (PageFormat::Webp.id(), "WebP"),
        ]),
        Some(PageFormat::Original.id().to_owned()),
    );
    format.summary = Some(
        "Ask the server to convert chapter pages. Original keeps them as they are.".to_owned(),
    );
    let mut refresh = Control::select(
        CHAPTER_REFRESH,
        "Check sources for new chapters",
        choices(&[
            (RefreshPolicy::Always.id(), "Every time a title opens"),
            (RefreshPolicy::Hour.id(), "If older than an hour"),
            (RefreshPolicy::SixHours.id(), "If older than 6 hours"),
            (RefreshPolicy::Day.id(), "If older than a day"),
            (RefreshPolicy::Never.id(), "Only when never checked"),
        ]),
        Some(RefreshPolicy::Hour.id().to_owned()),
    );
    refresh.summary =
        Some("How often opening a title asks its source for new chapters.".to_owned());
    let reading = ControlSection::new("reading", "Reading")
        .control(format)
        .control(refresh);

    SettingsForm::new(vec![connection, sources, reading])
}

/// What is missing or malformed in the settings, checked locally: no request is made and
/// nothing is written. Messages never repeat a value the user entered. An empty list means the
/// plugin can try to connect; only the server can say whether the credentials are accepted.
///
/// # Errors
/// Only a failure of the host to read a setting.
pub fn validate(host: &impl Host) -> ito_rs::Result<Vec<SettingIssue>> {
    let form = form();
    let values = ControlValues::settings_with(&form, |key| host.get_setting(key).ok().flatten());
    let mode = values
        .select(AUTH_MODE)?
        .and_then(AuthMode::from_id)
        .unwrap_or(AuthMode::None);
    let mut issues = Vec::new();

    match ServerUrl::parse(&host.get_setting(SERVER_URL)?.unwrap_or_default()) {
        Err(problem) => issues.push(issue(SERVER_URL, problem.sentence())),
        Ok(server) if mode.needs_credentials() && server.is_plain_http_to_public_host() => {
            issues.push(issue(
                SERVER_URL,
                "This address uses http://, so your sign-in details cross the network unencrypted. \
                 Use https:// if the server is not on your own network.",
            ));
        }
        Ok(_) => {}
    }

    if mode.needs_credentials() {
        let has_username = !values.text(USERNAME)?.trim().is_empty();
        let has_password = host
            .get_setting(PASSWORD)?
            .is_some_and(|password| !password.is_empty());
        match (has_username, has_password) {
            (true, true) => {}
            (true, false) => issues.push(issue(PASSWORD, "Enter the password for this username.")),
            (false, true) => issues.push(issue(USERNAME, "Enter the username for this password.")),
            (false, false) => issues.push(issue(
                USERNAME,
                "Enter your Suwayomi username and password.",
            )),
        }
    }

    // A saved value the controls reject, such as more than the pinned-source limit.
    issues.extend(
        values
            .issues()
            .iter()
            .map(|saved| issue(&saved.key, &saved.message)),
    );
    Ok(issues)
}

fn issue(key: &str, message: &str) -> SettingIssue {
    SettingIssue {
        key: key.to_owned(),
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeHost;
    use ito_rs::controls::validate_form;

    fn parse(raw: &str) -> String {
        ServerUrl::parse(raw).unwrap().base()
    }

    #[test]
    fn the_settings_form_is_within_the_sdk_limits() {
        validate_form(&form()).expect("the SDK accepts the settings form");
    }

    #[test]
    fn server_urls_are_normalised() {
        for (raw, expected) in [
            ("http://suwayomi.test:4567", "http://suwayomi.test:4567"),
            ("http://suwayomi.test:4567/", "http://suwayomi.test:4567"),
            (" https://s.example.com// ", "https://s.example.com"),
            ("HTTPS://S.example.com", "https://S.example.com"),
            ("http://s.test:4567/api/graphql", "http://s.test:4567"),
            ("http://s.test:4567/api/graphql/", "http://s.test:4567"),
            (
                "https://example.com/suwayomi/",
                "https://example.com/suwayomi",
            ),
            (
                "https://example.com/suwayomi/api/graphql",
                "https://example.com/suwayomi",
            ),
            ("http://192.168.1.20:4567", "http://192.168.1.20:4567"),
            ("http://[fd00::1]:4567/", "http://[fd00::1]:4567"),
        ] {
            assert_eq!(parse(raw), expected, "{raw:?}");
        }
    }

    #[test]
    fn the_origin_drops_the_path_prefix() {
        let url = ServerUrl::parse("https://example.com:8443/suwayomi/").unwrap();
        assert_eq!(url.origin(), "https://example.com:8443");
        assert_eq!(url.base(), "https://example.com:8443/suwayomi");
    }

    #[test]
    fn malformed_server_urls_are_rejected_with_a_reason() {
        for (raw, problem) in [
            ("", UrlProblem::Empty),
            ("   ", UrlProblem::Empty),
            ("suwayomi.test", UrlProblem::Scheme),
            ("ftp://suwayomi.test", UrlProblem::Scheme),
            ("http://", UrlProblem::Host),
            ("http:///path", UrlProblem::Host),
            ("http://user:pass@suwayomi.test", UrlProblem::Userinfo),
            ("http://suwayomi.test/?token=1", UrlProblem::QueryOrFragment),
            ("http://suwayomi.test#frag", UrlProblem::QueryOrFragment),
            ("http://suwayomi .test", UrlProblem::Characters),
            ("http://suwa\u{0}yomi.test", UrlProblem::Characters),
            ("http://suwayomi.test:port", UrlProblem::Characters),
            ("http://suwayomi.test:123456", UrlProblem::Characters),
            ("http://suwayomi.t\u{e9}st", UrlProblem::Characters),
        ] {
            assert_eq!(ServerUrl::parse(raw), Err(problem), "{raw:?}");
        }
    }

    #[test]
    fn plain_http_is_a_problem_only_off_the_users_own_network() {
        for (raw, public) in [
            ("http://suwayomi.example.com", true),
            ("http://203.0.113.7:4567", true),
            ("http://172.32.0.1", true),
            ("https://suwayomi.example.com", false),
            ("http://localhost:4567", false),
            ("http://192.168.1.20:4567", false),
            ("http://10.0.0.5", false),
            ("http://172.16.4.4", false),
            ("http://127.0.0.1:4567", false),
            ("http://suwayomi", false),
            ("http://nas.local:4567", false),
            ("http://[::1]:4567", false),
        ] {
            assert_eq!(
                ServerUrl::parse(raw)
                    .unwrap()
                    .is_plain_http_to_public_host(),
                public,
                "{raw}"
            );
        }
    }

    #[test]
    fn the_default_is_no_sign_in_and_the_documented_options() {
        let host = FakeHost::new().setting("server_url", "http://s.test:4567");
        let config = Config::load(&host).unwrap();
        assert_eq!(config.access, Access::None);
        assert_eq!(config.page_format, PageFormat::Original);
        assert_eq!(config.refresh, RefreshPolicy::Hour);
        assert!(!config.show_nsfw);
        assert!(config.pinned.is_empty());
        assert_eq!(config.languages, ["en", "all", "localsourcelang"]);
    }

    #[test]
    fn each_sign_in_mode_needs_a_username_and_password() {
        for mode in ["basic_auth", "simple_login", "ui_login"] {
            let base = FakeHost::new()
                .setting("server_url", "http://s.test")
                .setting("auth_mode", mode);
            assert!(
                matches!(Config::load(&base), Err(Failure::MissingCredentials)),
                "{mode}"
            );
            let user_only = base.setting("username", "reader");
            assert!(
                matches!(Config::load(&user_only), Err(Failure::MissingCredentials)),
                "{mode}"
            );
            let complete = user_only.setting("password", "pw");
            let config = Config::load(&complete).unwrap();
            assert_eq!(config.access.mode().id(), mode);
            assert_eq!(config.access.credentials().unwrap().username, "reader");
        }
    }

    #[test]
    fn credentials_hidden_by_the_mode_are_ignored() {
        let host = FakeHost::new()
            .setting("server_url", "http://s.test")
            .setting("auth_mode", "none")
            .setting("username", "left-over")
            .setting("password", "left-over");
        assert_eq!(Config::load(&host).unwrap().access, Access::None);
    }

    #[test]
    fn a_missing_or_malformed_url_needs_setup() {
        assert!(matches!(
            Config::load(&FakeHost::new()),
            Err(Failure::NotConfigured)
        ));
        let bad = FakeHost::new().setting("server_url", "ftp://nope");
        assert!(matches!(Config::load(&bad), Err(Failure::NotConfigured)));
    }

    #[test]
    fn invalid_pinned_ids_are_dropped() {
        let host = FakeHost::new()
            .setting("server_url", "http://s.test")
            .setting("pinned_sources", "[\"x1\",\"2\",\"-3\"]");
        let config = Config::load(&host).unwrap();
        let pinned: Vec<&str> = config.pinned.iter().map(SourceId::as_str).collect();
        assert_eq!(pinned, ["2", "-3"]);
    }

    #[test]
    fn languages_chosen_by_the_user_replace_the_defaults() {
        let host = FakeHost::new()
            .setting("server_url", "http://s.test")
            .setting("languages", "[\"ja\",\"all\"]");
        assert_eq!(Config::load(&host).unwrap().languages, ["ja", "all"]);
    }

    #[test]
    fn preferred_languages_also_offer_their_base_language() {
        assert_eq!(
            default_languages(&["pt-BR".to_owned(), "en".to_owned()]),
            ["pt-BR", "pt", "en", "all", "localsourcelang"]
        );
    }

    #[test]
    fn the_identity_changes_with_the_server_mode_or_user_but_not_the_password() {
        let make = |url: &str, mode: &str, user: &str, pass: &str| {
            let host = FakeHost::new()
                .setting("server_url", url)
                .setting("auth_mode", mode)
                .setting("username", user)
                .setting("password", pass);
            Config::load(&host).unwrap().identity()
        };
        let base = make("http://s.test", "ui_login", "a", "p");
        assert_eq!(base, make("http://s.test/", "ui_login", "a", "other"));
        assert_ne!(base, make("http://t.test", "ui_login", "a", "p"));
        assert_ne!(base, make("http://s.test", "simple_login", "a", "p"));
        assert_ne!(base, make("http://s.test", "ui_login", "b", "p"));
    }

    fn issues(host: &FakeHost) -> Vec<(String, String)> {
        validate(host)
            .unwrap()
            .into_iter()
            .map(|issue| (issue.key, issue.message))
            .collect()
    }

    #[test]
    fn validation_reports_what_is_missing_without_repeating_values() {
        assert_eq!(
            issues(&FakeHost::new()),
            [(
                "server_url".to_owned(),
                "Enter your Suwayomi server URL.".to_owned()
            )]
        );

        let secret_url = FakeHost::new().setting("server_url", "http://user:hunter2@s.test");
        let found = issues(&secret_url);
        assert_eq!(found.len(), 1);
        assert!(!found[0].1.contains("hunter2"), "{}", found[0].1);

        let ok = FakeHost::new().setting("server_url", "http://s.test:4567");
        assert!(issues(&ok).is_empty());
    }

    #[test]
    fn validation_covers_credentials_per_mode() {
        let base = FakeHost::new()
            .setting("server_url", "https://s.example.com")
            .setting("auth_mode", "ui_login");
        assert_eq!(
            issues(&base),
            [(
                "username".to_owned(),
                "Enter your Suwayomi username and password.".to_owned()
            )]
        );
        let user = base.setting("username", "reader");
        assert_eq!(issues(&user)[0].0, "password");
        let both = user.setting("password", "pw");
        assert!(issues(&both).is_empty());
    }

    #[test]
    fn validation_warns_about_unencrypted_credentials_only_when_there_are_any() {
        let signed_in = FakeHost::new()
            .setting("server_url", "http://suwayomi.example.com")
            .setting("auth_mode", "basic_auth")
            .setting("username", "reader")
            .setting("password", "pw");
        let found = issues(&signed_in);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "server_url");
        assert!(found[0].1.contains("unencrypted"));

        let anonymous = FakeHost::new().setting("server_url", "http://suwayomi.example.com");
        assert!(issues(&anonymous).is_empty());

        let lan = signed_in.setting("server_url", "http://192.168.1.2:4567");
        assert!(issues(&lan).is_empty());
    }

    #[test]
    fn a_saved_value_beyond_the_pin_limit_is_reported_and_ignored() {
        let ids: Vec<String> = (1..=9).map(|n| format!("\"{n}\"")).collect();
        let host = FakeHost::new()
            .setting("server_url", "http://s.test")
            .setting("pinned_sources", &format!("[{}]", ids.join(",")));
        assert_eq!(issues(&host)[0].0, "pinned_sources");
        assert!(Config::load(&host).unwrap().pinned.is_empty());
    }

    #[test]
    fn the_hosts_preferred_languages_are_the_default_source_languages() {
        let host = FakeHost::new()
            .preferred(&["pt-BR", "ja"])
            .setting("server_url", "http://s.test");
        assert_eq!(
            Config::load(&host).unwrap().languages,
            ["pt-BR", "pt", "ja", "all", "localsourcelang"]
        );
    }
}
