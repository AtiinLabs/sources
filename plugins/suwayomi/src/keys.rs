//! The identifiers the plugin hands out and reads back: media keys, chapter keys, listing ids
//! and image locators. Everything read back is parsed strictly, because a key or a locator is
//! stored by Ito and can outlive the server it was made for.

use std::fmt;

use crate::error::{Failure, Result};
use crate::mapping::PLUGIN_ID;

/// The server's numeric id of a manga.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MangaId(i32);

impl MangaId {
    pub fn new(id: i32) -> Self {
        Self(id)
    }

    pub fn get(self) -> i32 {
        self.0
    }
}

/// The server's numeric id of a chapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChapterId(i32);

impl ChapterId {
    pub fn new(id: i32) -> Self {
        Self(id)
    }

    pub fn get(self) -> i32 {
        self.0
    }

    /// The chapter key Ito stores: the decimal id.
    pub fn key(self) -> String {
        self.0.to_string()
    }

    /// Parses a chapter key.
    ///
    /// # Errors
    /// [`Failure::InvalidLink`] for anything but a canonical decimal id.
    pub fn parse(key: &str) -> Result<Self> {
        parse_id(key).map(Self).ok_or(Failure::InvalidLink)
    }
}

/// A source id. Suwayomi sends it as a 64-bit integer string and the plugin never does
/// arithmetic on it, so it stays text: digits with an optional leading minus.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceId(String);

impl SourceId {
    /// A source id, or `None` for anything that is not `-?[0-9]{1,20}`.
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('-').unwrap_or(text);
        (digits_within(digits, 20)).then(|| Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn digits_within(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// A positive-or-zero `Int` id in canonical decimal form, with no sign and no leading zeros.
fn parse_id(text: &str) -> Option<i32> {
    if !digits_within(text, 10) || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    text.parse().ok()
}

/// FNV-1a over the parts, in order.
fn fnv1a32(parts: &[&[u8]]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for part in parts {
        for &byte in *part {
            hash ^= u32::from(byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
    }
    hash
}

/// Four lowercase hex digits of FNV-1a over the parts, joined by newlines. Used to tie a
/// filter control to the filter it was made from.
pub fn short_fingerprint(parts: &[&str]) -> String {
    let mut bytes = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(part.as_bytes());
    }
    format!("{:04x}", fnv1a32(&[&bytes]) & 0xffff)
}

/// A hash of the parts as 16 lowercase hex digits (FNV-1a 64). It only recognises a changed
/// configuration; it is not a secret and nothing is recovered from it.
pub fn identity_digest(parts: &[&str]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            hash ^= u64::from(b'|');
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        for &byte in part.as_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

/// The media key Ito stores for a title: its server id and a signature of where it came from.
///
/// Ids are server-local, so after the user points the plugin at another server a stored key
/// must not open a different title. The signature covers the source id and the title's own
/// `url`, which another server will not share by chance.
pub fn media_key(id: MangaId, source_id: &str, url: &str) -> String {
    format!("{}.{:08x}", id.0, signature(source_id, url))
}

fn signature(source_id: &str, url: &str) -> u32 {
    fnv1a32(&[source_id.as_bytes(), b"\n", url.as_bytes()])
}

/// A parsed media key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaKey {
    manga: MangaId,
    signature: u32,
}

impl MediaKey {
    /// Parses a media key.
    ///
    /// # Errors
    /// [`Failure::InvalidLink`] for a key the plugin did not produce.
    pub fn parse(key: &str) -> Result<Self> {
        let (id, signature) = key.split_once('.').ok_or(Failure::InvalidLink)?;
        let id = parse_id(id).ok_or(Failure::InvalidLink)?;
        let canonical = signature.len() == 8
            && signature
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if !canonical {
            return Err(Failure::InvalidLink);
        }
        let signature = u32::from_str_radix(signature, 16).map_err(|_| Failure::InvalidLink)?;
        Ok(Self {
            manga: MangaId(id),
            signature,
        })
    }

    pub fn manga(self) -> MangaId {
        self.manga
    }

    /// Whether the title the server returned for this id is the one the key was made for.
    pub fn matches(self, source_id: &str, url: &str) -> bool {
        self.signature == signature(source_id, url)
    }

    /// Checks the title the server returned.
    ///
    /// # Errors
    /// [`Failure::TitleNotFound`] when the server's title is another one.
    pub fn verify(self, source_id: &str, url: &str) -> Result<()> {
        self.matches(source_id, url)
            .then_some(())
            .ok_or(Failure::TitleNotFound)
    }
}

/// What a source listing shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceListing {
    Popular,
    Latest,
}

/// A listing id: which list of titles to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListingId {
    /// The whole server library.
    Library,
    /// One library category.
    LibraryCategory(i32),
    /// Library titles in no category.
    LibraryNone,
    /// The server's reading history.
    History,
    /// Unread chapters of library titles, newest fetched first.
    Updates,
    /// A source's popular or latest titles.
    Source { id: SourceId, kind: SourceListing },
}

impl ListingId {
    /// Parses a listing id.
    ///
    /// # Errors
    /// [`Failure::InvalidLink`] for an id the plugin did not produce.
    pub fn parse(id: &str) -> Result<Self> {
        match id {
            "library" => return Ok(Self::Library),
            "library:none" => return Ok(Self::LibraryNone),
            "history" => return Ok(Self::History),
            "updates" => return Ok(Self::Updates),
            _ => {}
        }
        if let Some(category) = id.strip_prefix("library:cat:") {
            return parse_id(category)
                .map(Self::LibraryCategory)
                .ok_or(Failure::InvalidLink);
        }
        let rest = id.strip_prefix("src:").ok_or(Failure::InvalidLink)?;
        let (source, kind) = rest.rsplit_once(':').ok_or(Failure::InvalidLink)?;
        let kind = match kind {
            "popular" => SourceListing::Popular,
            "latest" => SourceListing::Latest,
            _ => return Err(Failure::InvalidLink),
        };
        let id = SourceId::parse(source).ok_or(Failure::InvalidLink)?;
        Ok(Self::Source { id, kind })
    }

    /// The id Ito passes back to the plugin.
    pub fn id(&self) -> String {
        match self {
            Self::Library => "library".to_owned(),
            Self::LibraryCategory(category) => format!("library:cat:{category}"),
            Self::LibraryNone => "library:none".to_owned(),
            Self::History => "history".to_owned(),
            Self::Updates => "updates".to_owned(),
            Self::Source { id, kind } => format!(
                "src:{id}:{}",
                match kind {
                    SourceListing::Popular => "popular",
                    SourceListing::Latest => "latest",
                }
            ),
        }
    }
}

/// The locator of a title's cover. `fetched_at` is `thumbnailUrlLastFetched`, in seconds; zero
/// means the cover has never been fetched and adds no version. The thumbnail endpoint answers
/// every query string like the bare path, so `?v=` only makes Ito reload a cover the server
/// has replaced.
pub fn cover_locator(manga: MangaId, fetched_at: i64) -> String {
    let path = format!("api/v1/manga/{}/thumbnail", manga.0);
    if fetched_at > 0 {
        format!("ito://{PLUGIN_ID}/{path}?v={fetched_at}")
    } else {
        format!("ito://{PLUGIN_ID}/{path}")
    }
}

/// The locator of a page, from the path the server returned (`/api/v1/manga/…`), verbatim: the
/// number after `chapter/` is the chapter's source order and must not be rewritten.
///
/// # Errors
/// [`Failure::Unreadable`] when the server returned a path of another shape.
pub fn page_locator(server_path: &str) -> Result<String> {
    let path = server_path.strip_prefix('/').unwrap_or(server_path);
    if is_valid_locator(path) {
        Ok(format!("ito://{PLUGIN_ID}/{path}"))
    } else {
        Err(Failure::Unreadable)
    }
}

/// Whether `path` (what follows the plugin id in an `ito://` locator, query included) is one
/// of the two shapes the plugin hands out:
///
/// - `api/v1/manga/<id>/thumbnail` with an optional `?v=<digits>`;
/// - `api/v1/manga/<id>/chapter/<order>/page/<n>` with an optional `?format=<mime>`.
///
/// Anything else is refused before credentials are attached to a request.
pub fn is_valid_locator(path: &str) -> bool {
    let (route, query) = match path.split_once('?') {
        Some((route, query)) => (route, Some(query)),
        None => (path, None),
    };
    let segments: Vec<&str> = route.split('/').collect();
    match segments.as_slice() {
        ["api", "v1", "manga", id, "thumbnail"] => {
            digits_within(id, 10)
                && query.is_none_or(|query| {
                    query
                        .strip_prefix("v=")
                        .is_some_and(|version| digits_within(version, 20))
                })
        }
        ["api", "v1", "manga", id, "chapter", order, "page", number] => {
            digits_within(id, 10)
                && digits_within(order, 10)
                && digits_within(number, 6)
                && query.is_none_or(|query| {
                    query.strip_prefix("format=").is_some_and(|format| {
                        (1..=40).contains(&format.len())
                            && format
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || b"%._-".contains(&byte))
                    })
                })
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_media_key_round_trips_and_binds_the_title() {
        let key = media_key(MangaId::new(42), "2499283573021220255", "/manga/abc");
        let parsed = MediaKey::parse(&key).unwrap();
        assert_eq!(parsed.manga(), MangaId::new(42));
        assert!(parsed.matches("2499283573021220255", "/manga/abc"));
        assert!(
            !parsed.matches("2499283573021220255", "/manga/abd"),
            "the signature covers the url"
        );
        assert!(
            !parsed.matches("0", "/manga/abc"),
            "the signature covers the source"
        );
        assert!(key.len() <= 19, "{key}");
    }

    #[test]
    fn a_media_key_the_plugin_did_not_produce_is_rejected() {
        for bad in [
            "",
            "42",
            "42.",
            ".abcdef01",
            "42.ABCDEF01",
            "42.abcdef0",
            "42.abcdef012",
            "42.abcdefg1",
            "042.abcdef01",
            "-1.abcdef01",
            "+1.abcdef01",
            "99999999999.abcdef01",
            "2147483648.abcdef01",
            "42.abcdef01.x",
            "4 2.abcdef01",
        ] {
            assert!(
                matches!(MediaKey::parse(bad), Err(Failure::InvalidLink)),
                "{bad:?}"
            );
        }
        assert!(MediaKey::parse("2147483647.abcdef01").is_ok());
        assert!(MediaKey::parse("0.abcdef01").is_ok());
    }

    #[test]
    fn a_mismatched_signature_is_a_missing_title() {
        let parsed = MediaKey::parse(&media_key(MangaId::new(1), "0", "a")).unwrap();
        assert!(matches!(
            parsed.verify("0", "b"),
            Err(Failure::TitleNotFound)
        ));
    }

    #[test]
    fn chapter_keys_are_canonical_decimal_ids() {
        assert_eq!(ChapterId::parse("17").unwrap(), ChapterId::new(17));
        assert_eq!(ChapterId::new(17).key(), "17");
        for bad in ["", "-3", "03", "1a", "1.5", " 1", "99999999999", "../1"] {
            assert!(ChapterId::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn listing_ids_round_trip() {
        let ids = [
            "library",
            "library:none",
            "history",
            "updates",
            "library:cat:3",
            "src:2499283573021220255:popular",
            "src:-4242:latest",
            "src:0:popular",
        ];
        for text in ids {
            let parsed = ListingId::parse(text).unwrap();
            assert_eq!(parsed.id(), text);
        }
    }

    #[test]
    fn invalid_listing_ids_are_rejected() {
        for bad in [
            "",
            "libraries",
            "library:cat:",
            "library:cat:-1",
            "library:cat:2147483648",
            "library:cat:1:2",
            "src:abc:popular",
            "src::popular",
            "src:1:other",
            "src:1",
            "src:123456789012345678901:popular",
            "src:1/../2:popular",
            "history:1",
        ] {
            assert!(
                matches!(ListingId::parse(bad), Err(Failure::InvalidLink)),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn source_ids_are_opaque_digit_strings() {
        assert!(SourceId::parse("-1").is_some());
        assert!(SourceId::parse("2499283573021220255").is_some());
        for bad in ["", "-", "--1", "1.5", "0x1", "１", "123456789012345678901"] {
            assert!(SourceId::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn locators_accept_only_the_two_shapes() {
        for good in [
            "api/v1/manga/1/thumbnail",
            "api/v1/manga/1/thumbnail?v=1796466118",
            "api/v1/manga/145/chapter/3/page/0",
            "api/v1/manga/145/chapter/3/page/27?format=image%2Fwebp",
            "api/v1/manga/2147483647/chapter/1/page/999999",
        ] {
            assert!(is_valid_locator(good), "{good}");
        }
        for bad in [
            "",
            "api/v1/manga/1/thumbnail/",
            "api/v1/manga/x/thumbnail",
            "api/v1/manga/1/thumbnail?v=",
            "api/v1/manga/1/thumbnail?v=1x",
            "api/v1/manga/1/thumbnail?token=abc",
            "api/v1/manga/1/thumbnail?v=1&token=abc",
            "api/v1/manga/1/thumbnail#frag",
            "api/v1/manga/1/chapter/2/page",
            "api/v1/manga/1/chapter/2/page/x",
            "api/v1/manga/1/chapter/2/page/1234567",
            "api/v1/manga/1/chapter/2/page/0?format=",
            "api/v1/manga/1/chapter/2/page/0?format=a/b",
            "api/v1/manga/1/chapter/2/page/0?format=a b",
            "api/v1/manga/1/chapter/2/page/0/extra",
            "api/v1/manga/../thumbnail",
            "api/v1/../v1/manga/1/thumbnail",
            "api/v1/extension/icon/example.source.local",
            "/api/v1/manga/1/thumbnail",
            "https://evil.test/api/v1/manga/1/thumbnail",
            "api/v1/manga/1/thumbnail\n",
            "api\\v1\\manga\\1\\thumbnail",
        ] {
            assert!(!is_valid_locator(bad), "{bad:?}");
        }
    }

    #[test]
    fn page_locators_keep_the_servers_path_verbatim() {
        let locator = page_locator("/api/v1/manga/145/chapter/3/page/0").unwrap();
        assert_eq!(
            locator,
            format!("ito://{PLUGIN_ID}/api/v1/manga/145/chapter/3/page/0")
        );
        let converted = page_locator("/api/v1/manga/2/chapter/1/page/1?format=image%2Fwebp");
        assert_eq!(
            converted.unwrap(),
            format!("ito://{PLUGIN_ID}/api/v1/manga/2/chapter/1/page/1?format=image%2Fwebp")
        );
        assert!(matches!(
            page_locator("/somewhere/else"),
            Err(Failure::Unreadable)
        ));
    }

    #[test]
    fn cover_locators_carry_the_fetch_time_only_when_there_is_one() {
        assert_eq!(
            cover_locator(MangaId::new(5), 1796469532),
            format!("ito://{PLUGIN_ID}/api/v1/manga/5/thumbnail?v=1796469532")
        );
        assert_eq!(
            cover_locator(MangaId::new(5), 0),
            format!("ito://{PLUGIN_ID}/api/v1/manga/5/thumbnail")
        );
    }

    #[test]
    fn digests_differ_by_part_boundaries() {
        assert_ne!(identity_digest(&["ab", "c"]), identity_digest(&["a", "bc"]));
        assert_eq!(identity_digest(&["a", "b"]), identity_digest(&["a", "b"]));
        assert_eq!(identity_digest(&["a"]).len(), 16);
    }
}
