//! How requests prove who is asking: the API key, the sign-in traded for the account's key,
//! the JWT fallback for servers that refuse `x-api-key`, and what each leaves behind.

use ito_rs::Error;
use ito_rs::error::ErrorCategory;

use crate::api::Client;
use crate::host::Method;
use crate::session;
use crate::testing::{BASE, FakeHost, KEY, fixtures, header, message};

const ACCOUNT: &str = "https://kavita.test/api/Account";
const LOGIN: &str = "https://kavita.test/api/Account/login";
const EXCHANGE: &str =
    "https://kavita.test/api/Plugin/authenticate?apiKey=test-api-key&pluginName=Ito";

fn account_json() -> &'static str {
    fixtures::ACCOUNT_READER
}

fn signed_in_host() -> FakeHost {
    FakeHost::new()
        .setting("server_url", BASE)
        .setting("username", "reader")
        .setting("password", "an-example-password")
}

fn login_body(key: &str) -> String {
    format!(r#"{{"username":"reader","apiKey":"{key}","token":"jwt"}}"#)
}

#[test]
fn an_api_key_is_sent_as_x_api_key_and_nothing_else_authenticates() {
    let host = FakeHost::configured().respond(Method::Get, ACCOUNT, 200, account_json());
    Client::connect(&host).unwrap().account().unwrap();

    let requests = host.requests();
    assert_eq!(
        requests.len(),
        1,
        "no sign-in or exchange for a working key"
    );
    assert_eq!(header(&requests[0], "x-api-key"), Some(KEY));
    assert_eq!(header(&requests[0], "Authorization"), None);
    assert_eq!(header(&requests[0], "Accept"), Some("application/json"));
}

#[test]
fn a_server_that_refuses_the_header_trades_the_key_for_a_jwt() {
    let host = FakeHost::configured()
        .respond_with_header(Method::Get, ACCOUNT, ("x-api-key", KEY), 401, "")
        .respond_with_header(
            Method::Get,
            ACCOUNT,
            ("Authorization", "Bearer jwt-from-server"),
            200,
            account_json(),
        )
        .respond(
            Method::Post,
            EXCHANGE,
            200,
            r#"{"username":"reader","token":"jwt-from-server","apiKey":"test-api-key"}"#,
        );
    let client = Client::connect(&host).unwrap();
    client.account().unwrap();
    // The JWT is kept for the rest of the operation: no second exchange.
    client.account().unwrap();

    assert_eq!(
        host.calls(),
        [
            "Get /api/Account",
            "Post /api/Plugin/authenticate?apiKey=test-api-key&pluginName=Ito",
            "Get /api/Account",
            "Get /api/Account",
        ]
    );
    assert_eq!(
        header(&host.requests()[3], "Authorization"),
        Some("Bearer jwt-from-server")
    );
}

#[test]
fn a_key_the_server_refuses_everywhere_is_a_rejection_after_one_exchange() {
    let host = FakeHost::configured()
        .respond(Method::Get, ACCOUNT, 401, "")
        .respond(Method::Post, EXCHANGE, 401, "");
    let error = Client::connect(&host).unwrap().account().unwrap_err();
    assert_eq!(message(error), "Kavita rejected the API key (HTTP 401).");
    assert_eq!(host.requests().len(), 2);
}

#[test]
fn the_key_in_an_exchange_url_is_percent_encoded() {
    let host = FakeHost::new()
        .setting("server_url", BASE)
        .setting("api_key", "a&b=c d")
        .respond(Method::Get, ACCOUNT, 401, "")
        .respond(
            Method::Post,
            "https://kavita.test/api/Plugin/authenticate?apiKey=a%26b%3Dc%20d&pluginName=Ito",
            401,
            "",
        );
    let _ = Client::connect(&host).unwrap().account();
    assert_eq!(
        host.calls()[1],
        "Post /api/Plugin/authenticate?apiKey=a%26b%3Dc%20d&pluginName=Ito"
    );
}

#[test]
fn a_sign_in_is_traded_for_the_accounts_key_once_and_the_key_is_remembered() {
    let host = signed_in_host()
        .respond(Method::Post, LOGIN, 200, login_body("account-key"))
        .respond(Method::Get, ACCOUNT, 200, account_json());

    Client::connect(&host).unwrap().account().unwrap();
    Client::connect(&host).unwrap().account().unwrap();

    let calls = host.calls();
    assert_eq!(
        calls,
        [
            "Post /api/Account/login",
            "Get /api/Account",
            "Get /api/Account"
        ],
        "the second operation reuses the remembered key"
    );
    let requests = host.requests();
    let body: serde_json::Value =
        serde_json::from_slice(requests[0].body.as_deref().unwrap()).unwrap();
    assert_eq!(body["username"], "reader");
    assert_eq!(body["password"], "an-example-password");
    for request in &requests[1..] {
        assert_eq!(header(request, "x-api-key"), Some("account-key"));
    }
}

#[test]
fn a_remembered_key_belongs_to_one_server_and_username() {
    let host = signed_in_host()
        .respond(Method::Post, LOGIN, 200, login_body("account-key"))
        .respond(Method::Get, ACCOUNT, 200, account_json());
    Client::connect(&host).unwrap().account().unwrap();

    host.set_setting("username", "someone else");
    Client::connect(&host).unwrap();
    host.set_setting("server_url", "https://other.test");
    host.add_response(
        Method::Post,
        "https://other.test/api/Account/login",
        200,
        login_body("other-key"),
    );
    Client::connect(&host).unwrap();
    assert_eq!(
        host.calls()
            .iter()
            .filter(|call| call.contains("login"))
            .count(),
        3,
        "a new username signs in again, and so does a new server"
    );
}

#[test]
fn a_changed_password_is_met_when_the_server_refuses_the_key_not_by_hashing_it() {
    let host = signed_in_host()
        .respond(Method::Post, LOGIN, 200, login_body("account-key"))
        .respond(Method::Get, ACCOUNT, 200, account_json());
    Client::connect(&host).unwrap().account().unwrap();
    host.set_setting("password", "a different password");
    Client::connect(&host).unwrap().account().unwrap();
    assert_eq!(
        host.calls()
            .iter()
            .filter(|call| call.contains("login"))
            .count(),
        1,
        "the stored key still works, so nothing signs in again"
    );
    // Nothing stored mentions either password.
    let stored = host.secret("session").expect("a remembered key");
    assert!(!stored.contains("password"));
}

#[test]
fn an_api_key_forgets_the_key_of_an_earlier_sign_in() {
    let host = signed_in_host()
        .respond(Method::Post, LOGIN, 200, login_body("account-key"))
        .respond(Method::Get, ACCOUNT, 200, account_json());
    Client::connect(&host).unwrap();
    assert!(host.secret("session").is_some());

    host.set_setting("api_key", KEY);
    Client::connect(&host).unwrap();
    assert_eq!(host.secret("session"), None);
}

#[test]
fn clearing_the_sign_in_forgets_the_key_too() {
    let host = signed_in_host().respond(Method::Post, LOGIN, 200, login_body("account-key"));
    Client::connect(&host).unwrap();
    assert!(host.secret("session").is_some());

    host.set_setting("password", "");
    let Err(failure) = Client::connect(&host) else {
        panic!("half a sign-in is not one");
    };
    assert!(matches!(failure, crate::error::Failure::MissingCredentials));
    assert_eq!(host.secret("session"), None);
}

#[test]
fn test_connection_signs_in_with_the_password_given_not_a_remembered_key() {
    let host = signed_in_host()
        .respond(Method::Post, LOGIN, 200, login_body("account-key"))
        .respond(Method::Get, ACCOUNT, 200, account_json())
        .json(Method::Get, "/api/Library/libraries", fixtures::LIBRARIES);
    crate::service::test_connection(&host).unwrap();
    crate::service::test_connection(&host).unwrap();
    assert_eq!(
        host.calls()
            .iter()
            .filter(|call| call.contains("login"))
            .count(),
        2,
        "a wrong password cannot pass on the strength of an earlier sign-in"
    );

    // And a rejected one leaves nothing remembered.
    let host = signed_in_host().respond(Method::Post, LOGIN, 401, "");
    session::remember_key(&host, &session::binding(BASE, "reader"), "old-key");
    assert!(crate::service::test_connection(&host).is_err());
    assert_eq!(host.secret("session"), None);
}

#[test]
fn a_remembered_key_the_server_no_longer_knows_is_replaced_once() {
    let host = signed_in_host();
    session::remember_key(&host, &session::binding(BASE, "reader"), "stale-key");
    let host = host
        .respond_with_header(Method::Get, ACCOUNT, ("x-api-key", "stale-key"), 401, "")
        .respond_with_header(
            Method::Get,
            ACCOUNT,
            ("x-api-key", "fresh-key"),
            200,
            account_json(),
        )
        .respond(Method::Post, LOGIN, 200, login_body("fresh-key"));

    Client::connect(&host).unwrap().account().unwrap();
    assert_eq!(
        host.calls(),
        [
            "Get /api/Account",
            "Post /api/Account/login",
            "Get /api/Account"
        ]
    );
    // The fresh key is what the next operation uses.
    let key = session::remembered_key(&host, &session::binding(BASE, "reader"));
    assert_eq!(key.as_deref(), Some("fresh-key"));
}

#[test]
fn a_key_that_still_fails_after_signing_in_is_a_rejection_not_a_loop() {
    let host = signed_in_host()
        .respond(Method::Post, LOGIN, 200, login_body("account-key"))
        .respond(Method::Get, ACCOUNT, 401, "");
    let error = Client::connect(&host).unwrap().account().unwrap_err();
    assert_eq!(
        message(error),
        "Kavita rejected the username or password (HTTP 401)."
    );
    assert_eq!(host.requests().len(), 2, "one sign-in, one refused request");
}

#[test]
fn a_wrong_password_is_a_rejection_carrying_the_unauthorized_category() {
    let host =
        signed_in_host().respond(Method::Post, LOGIN, 401, "Your credentials are not correct");
    let Err(failure) = Client::connect(&host) else {
        panic!("sign-in should fail");
    };
    let error: Error = failure.into();
    assert_eq!(error.category(), ErrorCategory::Unauthorized);
    assert_eq!(
        message(error),
        "Kavita rejected the username or password (HTTP 401)."
    );
    assert_eq!(host.secret("session"), None, "nothing is remembered");
}

#[test]
fn a_login_without_a_key_is_unreadable_not_a_blank_key() {
    let host = signed_in_host().respond(Method::Post, LOGIN, 200, r#"{"username":"reader"}"#);
    assert!(Client::connect(&host).is_err());
    assert_eq!(host.secret("session"), None);
}

#[test]
fn image_requests_carry_the_key_only_in_the_transient_url() {
    let host = FakeHost::configured();
    let client = Client::connect(&host).unwrap();
    let image = crate::image::Image::Page {
        chapter: 4,
        page: 1,
    };
    let request = client.image_request(&image);
    assert_eq!(
        request.url,
        "https://kavita.test/api/Reader/image?chapterId=4&page=1&extractPdf=true&apiKey=test-api-key"
    );
    let headers = request.headers.unwrap();
    assert_eq!(headers.len(), 1);
    assert!(headers["Accept"].starts_with("image/jpeg"));
    // The locator that is stored never holds the key.
    assert!(!image.locator().contains("test-api-key"));
}

#[test]
fn legacy_image_bytes_use_the_same_key_and_refuse_foreign_paths() {
    let host = FakeHost::configured().respond(
        Method::Get,
        "https://kavita.test/api/Image/series-cover?seriesId=3&apiKey=test-api-key",
        200,
        [1u8, 2, 3],
    );
    let client = Client::connect(&host).unwrap();
    assert_eq!(
        client.image("api/Image/series-cover?seriesId=3").unwrap(),
        [1, 2, 3]
    );
    assert!(client.image("api/Account").is_err());
    assert!(
        client
            .image("https://evil.test/api/Image/series-cover?seriesId=3")
            .is_err()
    );
    assert_eq!(host.requests().len(), 1, "a refused path sends nothing");
}

#[test]
fn a_dead_connection_is_a_network_error_without_the_url() {
    let host = FakeHost::configured().fail(Method::Get, ACCOUNT);
    let error: Error = Client::connect(&host)
        .unwrap()
        .account()
        .unwrap_err()
        .into();
    assert_eq!(error.category(), ErrorCategory::Network);
    let text = message(error);
    assert!(
        !text.contains("kavita.test") && !text.contains(KEY),
        "{text}"
    );
}

#[test]
fn ids_from_ito_must_be_plain_positive_numbers() {
    for good in ["1", "42", "999999999999999"] {
        assert!(crate::api::parse_id(good).is_ok(), "{good}");
    }
    for bad in [
        "",
        "0",
        "-1",
        "+1",
        "1.5",
        "1e3",
        " 1",
        "1/2",
        "1?x",
        "0x1",
        "1234567890123456",
        "../1",
    ] {
        assert!(crate::api::parse_id(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_captured_login_and_exchange_carry_a_key_and_token_and_debug_hides_them() {
    use crate::dto::LoginDto;
    for body in [fixtures::LOGIN, fixtures::PLUGIN_AUTHENTICATE] {
        let login: LoginDto = serde_json::from_str(body).unwrap();
        assert_eq!(login.api_key, fixtures::SECRET_MARKER);
        assert_eq!(login.token, fixtures::SECRET_MARKER);
        let shown = format!("{login:?}");
        assert!(
            !shown.contains(fixtures::SECRET_MARKER) && !shown.contains("reader"),
            "{shown}"
        );
    }
}

#[test]
fn a_captured_login_signs_the_client_in_with_the_key_it_carries() {
    let host = signed_in_host()
        .respond(Method::Post, LOGIN, 200, fixtures::LOGIN)
        .respond(Method::Get, ACCOUNT, 200, account_json());
    Client::connect(&host).unwrap().account().unwrap();
    assert_eq!(
        header(&host.requests()[1], "x-api-key"),
        Some(fixtures::SECRET_MARKER)
    );
}
