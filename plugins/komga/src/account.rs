//! What the signed-in Komga account may do.
//!
//! Komga gates its server-wide jobs and its collection writes on the `ADMIN` role and answers
//! anything else with a 403. The plugin reads the role from `GET /api/v2/users/me` so it can
//! disable those actions with a reason instead of offering something that will be refused. The
//! server stays the authority: a request is never withheld because of a role read earlier, and
//! a 403 is reported as the administrator requirement wherever it can only mean that.

use crate::api::Client;
use crate::dto::UserDto;
use crate::error::Result;
use crate::host::Host;

/// The reason shown beside an action only administrators can run.
pub const ADMIN_ONLY_REASON: &str = "Needs a Komga administrator account.";

/// Whether the account holds Komga's `ADMIN` role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// The account is an administrator.
    Administrator,
    /// The account is not an administrator.
    Standard,
    /// The server has no v2 account API, so the role is not known. Administrator actions stay
    /// offered and a 403 reports the requirement.
    Unknown,
}

impl Access {
    pub fn of(user: &UserDto) -> Self {
        if user
            .roles
            .iter()
            .any(|role| role.trim().eq_ignore_ascii_case("ADMIN"))
        {
            Access::Administrator
        } else {
            Access::Standard
        }
    }

    /// Whether an administrator-only action can be offered as available.
    pub fn may_administer(self) -> bool {
        self != Access::Standard
    }
}

/// The access of the signed-in account, from one request.
pub fn access(client: &Client<'_, impl Host>) -> Result<Access> {
    Ok(client
        .account()?
        .map_or(Access::Unknown, |user| Access::of(&user)))
}

/// The account's roles as a sentence fragment for a person, most powerful first.
pub fn describe_roles(user: &UserDto) -> String {
    let mut roles: Vec<String> = user.roles.iter().map(|role| role_label(role)).collect();
    // Komga lists ADMIN among the roles alphabetically; lead with it.
    roles.sort_by_key(|label| label != "Administrator");
    roles.dedup();
    if roles.is_empty() {
        "None".to_owned()
    } else {
        roles.join(", ")
    }
}

fn role_label(role: &str) -> String {
    match role.trim().to_ascii_uppercase().as_str() {
        "ADMIN" => "Administrator".to_owned(),
        "USER" => "User".to_owned(),
        "FILE_DOWNLOAD" => "File download".to_owned(),
        "PAGE_STREAMING" => "Page streaming".to_owned(),
        "KOBO_SYNC" => "Kobo sync".to_owned(),
        "KOREADER_SYNC" => "KOReader sync".to_owned(),
        other => {
            let words = other.replace('_', " ").to_ascii_lowercase();
            let mut chars = words.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(roles: &[&str]) -> UserDto {
        UserDto {
            roles: roles.iter().map(|role| (*role).to_owned()).collect(),
            ..UserDto::default()
        }
    }

    #[test]
    fn only_the_admin_role_makes_an_administrator() {
        assert_eq!(Access::of(&user(&["USER", "ADMIN"])), Access::Administrator);
        assert_eq!(Access::of(&user(&["admin"])), Access::Administrator);
        for roles in [&["USER"][..], &["FILE_DOWNLOAD", "ADMINISTRATOR"], &[]] {
            assert_eq!(Access::of(&user(roles)), Access::Standard, "{roles:?}");
        }
        assert!(Access::Administrator.may_administer());
        assert!(Access::Unknown.may_administer());
        assert!(!Access::Standard.may_administer());
    }

    #[test]
    fn roles_read_as_words_with_the_administrator_first() {
        assert_eq!(
            describe_roles(&user(&["ADMIN", "FILE_DOWNLOAD", "KOBO_SYNC", "USER"])),
            "Administrator, File download, Kobo sync, User"
        );
        assert_eq!(
            describe_roles(&user(&["FILE_DOWNLOAD", "ADMIN"])),
            "Administrator, File download"
        );
        assert_eq!(describe_roles(&user(&["FUTURE_ROLE"])), "Future role");
        assert_eq!(describe_roles(&user(&[])), "None");
    }
}
