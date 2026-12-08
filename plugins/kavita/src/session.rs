//! The auth key a username and password are traded for, and where it is remembered.
//!
//! Kavita authenticates requests with an auth key (`x-api-key`) and serves images only against
//! one in the URL, so a user who signs in with a username and password has to learn their key
//! once: `POST /api/Account/login` answers with the account's default key. The plugin keeps it
//! as a secret the host stores outside backups and logs, bound to the server and the username
//! it was obtained for, so changing either never reuses another account's key. The password is
//! no part of the binding, so nothing derived from it is stored; a changed password is met the
//! way an expired key is: the server refuses the key, which is dropped and obtained again. The
//! key is also dropped when the settings stop naming a username and password (an API key is
//! used instead, or the sign-in is cleared), so none outlives the sign-in it came from.

use serde::{Deserialize, Serialize};

use crate::host::Host;

/// The secret the key is kept under.
const SESSION: &str = "session";

#[derive(Serialize, Deserialize)]
struct Stored {
    binding: String,
    key: String,
}

/// FNV-1a over the server and the username. It only has to tell one account from another.
pub fn binding(server_url: &str, username: &str) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    for part in [server_url, username] {
        for byte in part.bytes().chain(std::iter::once(0)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(PRIME);
        }
    }
    format!("{hash:016x}")
}

/// The remembered key for exactly this server and username, if there is one.
pub fn remembered_key(host: &impl Host, binding: &str) -> Option<String> {
    let stored = host.get_setting(SESSION).ok().flatten()?;
    let stored: Stored = serde_json::from_str(&stored).ok()?;
    (stored.binding == binding && !stored.key.is_empty()).then_some(stored.key)
}

/// Remembers `key` for this server and username, replacing whatever was kept before.
pub fn remember_key(host: &impl Host, binding: &str, key: &str) {
    let stored = Stored {
        binding: binding.to_owned(),
        key: key.to_owned(),
    };
    if let Ok(json) = serde_json::to_string(&stored) {
        host.store_secret(SESSION, &json);
    }
}

/// Drops the remembered key, so the next request signs in again.
pub fn forget_key(host: &impl Host) {
    host.forget_secret(SESSION);
}

/// Drops the remembered key if there is one: for the requests that never use it, which are
/// most of them when an API key is configured, and so must not write anything.
pub fn forget_stale_key(host: &impl Host) {
    if host.get_setting(SESSION).ok().flatten().is_some() {
        forget_key(host);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeHost;

    #[test]
    fn a_key_is_only_reused_for_the_configuration_it_came_from() {
        let host = FakeHost::new();
        let mine = binding("https://kavita.test", "reader");
        remember_key(&host, &mine, "key-1");
        assert_eq!(remembered_key(&host, &mine).as_deref(), Some("key-1"));

        for other in [
            binding("https://other.test", "reader"),
            binding("https://kavita.test", "someone"),
        ] {
            assert_eq!(remembered_key(&host, &other), None);
        }
    }

    #[test]
    fn fields_cannot_be_shifted_across_the_binding() {
        assert_ne!(binding("ab", "c"), binding("a", "bc"));
    }

    #[test]
    fn the_stored_value_holds_neither_the_password_nor_the_username() {
        let host = FakeHost::new();
        remember_key(&host, &binding("https://k.test", "reader"), "key-1");
        let stored = host.secret("session").expect("a stored session");
        assert!(!stored.contains("reader") && !stored.contains("k.test"));
    }

    #[test]
    fn forgetting_removes_the_key() {
        let host = FakeHost::new();
        let mine = binding("s", "u");
        remember_key(&host, &mine, "key-1");
        forget_key(&host);
        assert_eq!(remembered_key(&host, &mine), None);
    }

    #[test]
    fn forgetting_a_stale_key_writes_nothing_when_there_is_none() {
        let host = FakeHost::new();
        forget_stale_key(&host);
        assert_eq!(host.secret("session"), None);
        remember_key(&host, &binding("s", "u"), "key-1");
        forget_stale_key(&host);
        assert_eq!(host.secret("session"), None);
    }

    #[test]
    fn an_unreadable_stored_value_is_no_key() {
        let host = FakeHost::new();
        host.store_secret("session", "not json");
        assert_eq!(remembered_key(&host, &binding("s", "u")), None);
    }
}
