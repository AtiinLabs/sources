//! What the signed-in Kavita account may do.
//!
//! Kavita gates its server-wide jobs and statistics on the `Admin` role and answers anything
//! else with a 403, and refuses collection changes to an account with the `Read Only` role.
//! The plugin reads the roles from `GET /api/Account` so it can disable those actions with a
//! reason instead of offering something that will be refused. The server stays the authority:
//! a request is never withheld because of a role read earlier, and a 403 is reported as the
//! administrator requirement wherever it can only mean that.

use crate::api::Client;
use crate::dto::AccountDto;
use crate::error::Result;
use crate::host::Host;

/// The reason shown beside an action only administrators can run.
pub const ADMIN_ONLY_REASON: &str = "Needs a Kavita administrator account.";

/// The reason shown beside a change a read-only account cannot make.
pub const READ_ONLY_REASON: &str = "This Kavita account is read-only.";

/// The roles of the signed-in account that decide what the plugin offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    pub administrator: bool,
    pub read_only: bool,
}

impl Access {
    pub fn of(account: &AccountDto) -> Self {
        let has = |role: &str| {
            account
                .roles
                .iter()
                .any(|name| name.trim().eq_ignore_ascii_case(role))
        };
        Self {
            administrator: has("Admin"),
            read_only: has("Read Only"),
        }
    }

    /// Whether the account may change collections and reading lists. Administrators are never
    /// held back by the read-only role.
    pub fn may_edit_lists(self) -> bool {
        self.administrator || !self.read_only
    }
}

/// The access of the signed-in account, from one request.
pub fn access(client: &Client<'_, impl Host>) -> Result<Access> {
    Ok(Access::of(&client.account()?))
}

/// The account's roles as a sentence fragment for a person, most powerful first.
pub fn describe_roles(account: &AccountDto) -> String {
    let mut labels: Vec<&str> = account.roles.iter().map(|role| role_label(role)).collect();
    labels.sort_by_key(|label| (*label != "Administrator", *label != "Standard"));
    labels.dedup();
    if labels.is_empty() {
        "None".to_owned()
    } else {
        labels.join(", ")
    }
}

fn role_label(role: &str) -> &str {
    match role.trim() {
        "Admin" => "Administrator",
        "Pleb" => "Standard",
        "Download" => "Download",
        "Bookmark" => "Bookmark",
        "Change Password" => "Change password",
        "Change Restriction" => "Change restriction",
        "Login" => "Login",
        "Read Only" => "Read only",
        "Promote" => "Promote",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(roles: &[&str]) -> AccountDto {
        AccountDto {
            roles: roles.iter().map(|role| (*role).to_owned()).collect(),
            ..AccountDto::default()
        }
    }

    #[test]
    fn only_the_admin_role_makes_an_administrator() {
        assert!(Access::of(&account(&["Login", "Admin"])).administrator);
        assert!(Access::of(&account(&["admin"])).administrator);
        for roles in [&["Pleb"][..], &["Administrator"], &[]] {
            assert!(!Access::of(&account(roles)).administrator, "{roles:?}");
        }
    }

    #[test]
    fn a_read_only_account_cannot_edit_lists_unless_it_administers() {
        assert!(!Access::of(&account(&["Pleb", "Read Only"])).may_edit_lists());
        assert!(Access::of(&account(&["Pleb"])).may_edit_lists());
        assert!(Access::of(&account(&["Admin", "Read Only"])).may_edit_lists());
    }

    #[test]
    fn roles_read_as_words_with_the_administrator_first() {
        assert_eq!(
            describe_roles(&account(&[
                "Pleb", "Download", "Bookmark", "Login", "Admin"
            ])),
            "Administrator, Standard, Download, Bookmark, Login"
        );
        assert_eq!(describe_roles(&account(&["Read Only"])), "Read only");
        assert_eq!(describe_roles(&account(&["Future Role"])), "Future Role");
        assert_eq!(describe_roles(&account(&[])), "None");
    }
}
