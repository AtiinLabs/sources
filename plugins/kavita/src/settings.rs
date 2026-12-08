//! The plugin's settings: what the user configures in Ito, and how it becomes a request.
//!
//! Settings are read from the host on every call (see [`Settings::load`]) and nothing is
//! cached here, so a change in the settings screen applies to the very next request.

use std::fmt;

use ito_rs::controls::{Control, ControlKind, ControlSection, SettingsForm, TextControl};
use ito_rs::models::SettingIssue;
use ito_rs::site::{HttpPolicy, OriginUse, SiteDeclaration, UserOrigin};

use crate::error::{self, Result};
use crate::host::Host;

pub const SERVER_URL: &str = "server_url";
pub const API_KEY: &str = "api_key";
pub const USERNAME: &str = "username";
pub const PASSWORD: &str = "password";

/// The settings screen Ito shows for this plugin.
///
/// The server URL is a URL control because Ito treats it as the user's server (see [`site`]);
/// the API key and the password are secrets, so the host keeps them out of plain storage and
/// backups.
pub fn form() -> SettingsForm {
    let mut server = Control::text(SERVER_URL, "Server URL", "");
    server.summary =
        Some("The address of your Kavita server. A reverse-proxy path is kept.".into());
    if let ControlKind::Text(text) = &mut server.kind {
        text.flags = TextControl::URL;
        text.placeholder = Some("https://kavita.example.com".into());
    }
    let mut api_key = Control::secret(API_KEY, "API key");
    api_key.summary = Some(
        "Kavita ≥ 0.9.1: User settings → Manage auth keys. Wins over the sign-in below.".into(),
    );
    let mut username = Control::text(USERNAME, "Username", "");
    username.summary = Some("Only used when no API key is set".into());
    let password = Control::secret(PASSWORD, "Password");
    SettingsForm::new(vec![
        ControlSection::new("connection", "Connection")
            .control(server)
            .control(api_key)
            .control(username)
            .control(password),
    ])
}

/// The server the user configured, as Ito's site authority: Ito asks the user to approve this
/// one origin and then allows sync, management pages, actions and images against it.
///
/// Changing the API key, the username or the password replaces the account the approval was
/// given for, so Ito asks again. The approval names no account: an API key wins over a
/// username, so the username can describe an account other than the one the key signs in as,
/// and the key itself is a secret that is never shown.
pub fn site() -> SiteDeclaration {
    SiteDeclaration {
        v: 1,
        user_origin: Some(UserOrigin {
            setting_id: SERVER_URL.into(),
            label: Some("Kavita server".into()),
            http: HttpPolicy::PrivateNetworkOnly,
            uses: vec![
                OriginUse::Sync,
                OriginUse::Pages,
                OriginUse::Actions,
                OriginUse::Images,
            ],
            account_setting_ids: vec![API_KEY.into(), USERNAME.into(), PASSWORD.into()],
            account_label_setting_id: None,
        }),
        manifest_origin: None,
    }
}

/// How the user proved who they are, for the sentence that names a rejection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    ApiKey,
    Password,
}

/// How requests prove who is asking.
#[derive(Clone, PartialEq, Eq)]
pub enum Credentials {
    /// An auth key the user created in Kavita.
    ApiKey(String),
    /// An account sign-in; the plugin trades it for the account's own key once and remembers
    /// that key (see [`crate::session`]).
    Password { username: String, password: String },
}

impl Credentials {
    pub fn kind(&self) -> AuthKind {
        match self {
            Credentials::ApiKey(_) => AuthKind::ApiKey,
            Credentials::Password { .. } => AuthKind::Password,
        }
    }
}

// Credentials must never reach a log or a failed assertion.
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Credentials::ApiKey(_) => f.write_str("Credentials::ApiKey(<redacted>)"),
            Credentials::Password { .. } => f.write_str("Credentials::Password(<redacted>)"),
        }
    }
}

/// A usable configuration: where the server is and how to authenticate to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Without a trailing slash, so paths are appended as `{server_url}/api/...`.
    pub server_url: String,
    pub credentials: Credentials,
}

impl Settings {
    /// Reads the settings from the host. Fails with a sentence for the user if the plugin
    /// is not configured.
    pub fn load(host: &impl Host) -> Result<Self> {
        Self::from_values(
            host.get_setting(SERVER_URL)?,
            host.get_setting(API_KEY)?,
            host.get_setting(USERNAME)?,
            host.get_setting(PASSWORD)?,
        )
    }

    /// Settings from raw stored values. A missing or blank value counts as unset.
    ///
    /// An API key wins over a username and password; a username without a password (or the
    /// reverse) is not a login.
    fn from_values(
        server_url: Option<String>,
        api_key: Option<String>,
        username: Option<String>,
        password: Option<String>,
    ) -> Result<Self> {
        let server_url = server_url
            .as_deref()
            .and_then(normalize_server_url)
            .ok_or_else(error::not_configured)?;

        let api_key = api_key
            .map(|key| key.trim().to_owned())
            .filter(|key| !key.is_empty());
        let username = username
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        // Passwords may legitimately start or end with spaces, so only an empty one is unset.
        let password = password.filter(|password| !password.is_empty());

        let credentials = match (api_key, username, password) {
            (Some(key), _, _) => Credentials::ApiKey(key),
            (None, Some(username), Some(password)) => Credentials::Password { username, password },
            _ => return Err(error::missing_credentials()),
        };
        Ok(Self {
            server_url,
            credentials,
        })
    }
}

/// Trims whitespace and trailing slashes, so `" https://kavita.example.com/ "` becomes
/// `"https://kavita.example.com"`. A path prefix (`https://example.com/kavita`) is kept.
/// Returns `None` for an empty value.
pub fn normalize_server_url(raw: &str) -> Option<String> {
    let url = raw
        .trim_start()
        .trim_end_matches(|c: char| c == '/' || c.is_whitespace());
    if url.is_empty() {
        None
    } else {
        Some(url.to_owned())
    }
}

/// What is missing or malformed in the settings, checked locally: no request is made and
/// nothing is written. Messages never repeat a value the user entered. An empty list means the
/// plugin can try to connect; only the server can say whether the credentials are accepted.
pub fn validate(host: &impl Host) -> ito_rs::Result<Vec<SettingIssue>> {
    let server_url = host.get_setting(SERVER_URL)?;
    let has_api_key = host
        .get_setting(API_KEY)?
        .is_some_and(|key| !key.trim().is_empty());
    let has_username = host
        .get_setting(USERNAME)?
        .is_some_and(|name| !name.trim().is_empty());
    let has_password = host
        .get_setting(PASSWORD)?
        .is_some_and(|password| !password.is_empty());

    let mut issues = Vec::new();
    match server_url.as_deref().and_then(normalize_server_url) {
        None => issues.push(issue(SERVER_URL, "Enter your Kavita server URL.")),
        Some(url) if !has_http_scheme(&url) => issues.push(issue(
            SERVER_URL,
            "The server URL must start with http:// or https://.",
        )),
        Some(_) => {}
    }
    if !has_api_key {
        match (has_username, has_password) {
            (true, true) => {}
            (true, false) => issues.push(issue(PASSWORD, "Enter the password for this username.")),
            (false, true) => issues.push(issue(USERNAME, "Enter the username for this password.")),
            (false, false) => issues.push(issue(
                API_KEY,
                "Enter an API key, or a username and password.",
            )),
        }
    }
    Ok(issues)
}

fn has_http_scheme(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    ["http://", "https://"].iter().any(|scheme| {
        lower
            .strip_prefix(scheme)
            .is_some_and(|rest| !rest.is_empty())
    })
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
    use crate::testing::{BASE, FakeHost, message};
    use ito_rs::Error;
    use ito_rs::error::ErrorCategory;

    fn load(host: &FakeHost) -> Result<Settings> {
        Settings::load(host)
    }

    #[test]
    fn an_api_key_is_a_complete_configuration() {
        let settings = load(
            &FakeHost::new()
                .setting("server_url", BASE)
                .setting("api_key", " k "),
        )
        .unwrap();
        assert_eq!(settings.server_url, BASE);
        assert_eq!(settings.credentials, Credentials::ApiKey("k".into()));
    }

    #[test]
    fn a_username_and_password_are_a_login() {
        let host = FakeHost::new()
            .setting("server_url", BASE)
            .setting("username", " reader ")
            .setting("password", " pass ");
        assert_eq!(
            load(&host).unwrap().credentials,
            Credentials::Password {
                username: "reader".into(),
                // A password may start or end with spaces.
                password: " pass ".into()
            }
        );
    }

    #[test]
    fn an_api_key_wins_over_a_login() {
        let host = FakeHost::new()
            .setting("server_url", BASE)
            .setting("api_key", "k")
            .setting("username", "u")
            .setting("password", "p");
        assert_eq!(
            load(&host).unwrap().credentials,
            Credentials::ApiKey("k".into())
        );
    }

    #[test]
    fn half_a_login_is_not_a_login() {
        for host in [
            FakeHost::new()
                .setting("server_url", BASE)
                .setting("username", "u"),
            FakeHost::new()
                .setting("server_url", BASE)
                .setting("password", "p"),
            FakeHost::new()
                .setting("server_url", BASE)
                .setting("api_key", "  "),
        ] {
            let error: Error = load(&host).unwrap_err().into();
            assert_eq!(error.category(), ErrorCategory::NeedsSetup);
        }
    }

    #[test]
    fn a_missing_server_asks_for_the_server_first() {
        let error: Error = load(&FakeHost::new().setting("api_key", "k"))
            .unwrap_err()
            .into();
        assert_eq!(message(error), crate::error::NOT_CONFIGURED);
    }

    #[test]
    fn server_urls_lose_surrounding_blanks_and_trailing_slashes_but_keep_a_path() {
        assert_eq!(
            normalize_server_url(" https://kavita.test/ ").as_deref(),
            Some("https://kavita.test")
        );
        assert_eq!(
            normalize_server_url("https://kavita.test/library//").as_deref(),
            Some("https://kavita.test/library")
        );
        assert_eq!(normalize_server_url(" / "), None);
    }

    #[test]
    fn credentials_never_appear_in_debug_output() {
        let key = format!("{:?}", Credentials::ApiKey("secret-key".into()));
        let login = format!(
            "{:?}",
            Credentials::Password {
                username: "someone".into(),
                password: "hunter2".into()
            }
        );
        for text in [key, login] {
            assert!(!text.contains("secret-key") && !text.contains("hunter2"));
            assert!(!text.contains("someone"));
        }
    }

    #[test]
    fn validation_names_each_missing_part_without_echoing_values() {
        let issues = |host: FakeHost| -> Vec<(String, String)> {
            validate(&host)
                .unwrap()
                .into_iter()
                .map(|issue| (issue.key, issue.message))
                .collect()
        };
        assert_eq!(
            issues(FakeHost::new()),
            [
                (
                    "server_url".to_owned(),
                    "Enter your Kavita server URL.".to_owned()
                ),
                (
                    "api_key".to_owned(),
                    "Enter an API key, or a username and password.".to_owned()
                )
            ]
        );
        assert_eq!(
            issues(
                FakeHost::new()
                    .setting("server_url", "ftp://x")
                    .setting("api_key", "k")
            ),
            [(
                "server_url".to_owned(),
                "The server URL must start with http:// or https://.".to_owned()
            )]
        );
        assert_eq!(
            issues(
                FakeHost::new()
                    .setting("server_url", BASE)
                    .setting("username", "u")
            ),
            [(
                "password".to_owned(),
                "Enter the password for this username.".to_owned()
            )]
        );
        assert!(issues(FakeHost::configured()).is_empty());
    }

    #[test]
    fn the_server_is_declared_as_the_users_own_origin_with_its_account_settings() {
        let declared = site().user_origin.expect("a user origin");
        assert_eq!(declared.setting_id, "server_url");
        assert_eq!(
            declared.account_setting_ids,
            ["api_key", "username", "password"]
        );
        // An API key wins over a username, so the username would name the wrong account.
        assert_eq!(declared.account_label_setting_id, None);
        assert_eq!(declared.http, HttpPolicy::PrivateNetworkOnly);
    }
}
