//! The images the plugin serves, as `ito://com.atiinlabs.kavita/...` locators.
//!
//! A locator is the path that follows the plugin id: a Kavita image endpoint and its own
//! parameters, never a server, a credential or any other query. Ito resolves it through
//! `get_image_request` (or `handle_image` on older hosts), which is the only place the user's
//! key is attached. Everything a caller hands back is parsed into an [`Image`] and rebuilt
//! from its parts, so a path can only ever reach the endpoints below with numeric ids and a
//! validated EPUB resource path.

use crate::error::{self, Result};

/// The plugin id in an `ito://` locator.
pub const PLUGIN_ID: &str = "com.atiinlabs.kavita";

/// An image Kavita serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Image {
    SeriesCover(i64),
    CollectionCover(i64),
    ReadingListCover(i64),
    /// One page of an image archive, a PDF or an image folder. Counted from 0, as Ito counts.
    /// Kavita only renders a PDF page when asked to extract it, and ignores the flag for other
    /// formats, so every page asks.
    Page {
        chapter: i64,
        page: i64,
    },
    /// A resource inside an EPUB, by its path in the book.
    BookResource {
        chapter: i64,
        file: String,
    },
}

impl Image {
    /// The endpoint and its query, without a credential: `api/Image/series-cover?seriesId=1`.
    pub fn path(&self) -> String {
        match self {
            Image::SeriesCover(id) => format!("api/Image/series-cover?seriesId={id}"),
            Image::CollectionCover(id) => format!("api/Image/collection-cover?collectionId={id}"),
            Image::ReadingListCover(id) => {
                format!("api/Image/readinglist-cover?readingListId={id}")
            }
            Image::Page { chapter, page } => {
                format!("api/Reader/image?chapterId={chapter}&page={page}&extractPdf=true")
            }
            Image::BookResource { chapter, file } => {
                format!(
                    "api/Book/{chapter}/book-resources?file={}",
                    encode_component(file)
                )
            }
        }
    }

    /// The `ito://` locator for this image.
    pub fn locator(&self) -> String {
        format!("ito://{PLUGIN_ID}/{}", self.path())
    }

    /// Parses the part of a locator that follows the plugin id. Anything that is not exactly
    /// one of the shapes [`Image::path`] builds is refused, including a query that carries a
    /// credential, so a caller can never widen what is requested with the user's key.
    ///
    /// # Errors
    ///
    /// Fails for any path that is not exactly one of the shapes [`Image::path`] builds.
    pub fn parse(path: &str) -> Result<Self> {
        let (endpoint, query) = path.split_once('?').ok_or_else(error::invalid_image_path)?;
        let params = Query::parse(query)?;
        let image = match endpoint {
            "api/Image/series-cover" => Image::SeriesCover(params.single_id("seriesId")?),
            "api/Image/collection-cover" => {
                Image::CollectionCover(params.single_id("collectionId")?)
            }
            "api/Image/readinglist-cover" => {
                Image::ReadingListCover(params.single_id("readingListId")?)
            }
            "api/Reader/image" => {
                let [
                    ("chapterId", chapter),
                    ("page", page),
                    ("extractPdf", "true"),
                ] = params.pairs.as_slice()
                else {
                    return Err(error::invalid_image_path());
                };
                Image::Page {
                    chapter: parse_number(chapter)?,
                    page: parse_number(page)?,
                }
            }
            other => {
                let chapter = other
                    .strip_prefix("api/Book/")
                    .and_then(|rest| rest.strip_suffix("/book-resources"))
                    .ok_or_else(error::invalid_image_path)?;
                let [("file", file)] = params.pairs.as_slice() else {
                    return Err(error::invalid_image_path());
                };
                Image::BookResource {
                    chapter: parse_number(chapter)?,
                    file: decode_resource_path(file)?,
                }
            }
        };
        Ok(image)
    }
}

/// A query string of `name=value` pairs, in order, each name and value still encoded.
struct Query<'a> {
    pairs: Vec<(&'a str, &'a str)>,
}

impl<'a> Query<'a> {
    fn parse(query: &'a str) -> Result<Self> {
        if query.is_empty()
            || query
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '#'))
        {
            return Err(error::invalid_image_path());
        }
        let pairs = query
            .split('&')
            .map(|pair| pair.split_once('=').ok_or_else(error::invalid_image_path))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { pairs })
    }

    fn single_id(&self, name: &str) -> Result<i64> {
        match self.pairs.as_slice() {
            [(key, value)] if *key == name => parse_number(value),
            _ => Err(error::invalid_image_path()),
        }
    }
}

/// A positive integer written with digits only.
pub fn parse_number(text: &str) -> Result<i64> {
    let valid = !text.is_empty() && text.len() <= 15 && text.bytes().all(|b| b.is_ascii_digit());
    if !valid {
        return Err(error::invalid_image_path());
    }
    text.parse().map_err(|_| error::invalid_image_path())
}

/// Percent-encodes everything but RFC 3986 unreserved characters, so a value can never end a
/// parameter or start another.
pub fn encode_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    out
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes a percent-encoded value exactly once. A stray `%`, a decoded `%` or a decoded
/// separator is refused, so a second decoder downstream could not read it differently.
fn decode_once(value: &str) -> Result<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let high = bytes.get(at + 1).copied().and_then(hex);
            let low = bytes.get(at + 2).copied().and_then(hex);
            let (Some(high), Some(low)) = (high, low) else {
                return Err(error::invalid_image_path());
            };
            let byte = high * 16 + low;
            if byte == b'%' {
                return Err(error::invalid_image_path());
            }
            decoded.push(byte);
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| error::invalid_image_path())
}

fn safe_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "." | "..")
        && !segment
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':' | '%'))
}

/// A path inside an EPUB: slash-separated, relative, with no empty, `.` or `..` segment.
pub fn decode_resource_path(value: &str) -> Result<String> {
    let path = decode_once(value)?;
    if !path.split('/').all(safe_segment) {
        return Err(error::invalid_image_path());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_image_round_trips_through_its_locator() {
        for image in [
            Image::SeriesCover(7),
            Image::CollectionCover(3),
            Image::ReadingListCover(12),
            Image::Page {
                chapter: 41,
                page: 0,
            },
            Image::BookResource {
                chapter: 18,
                file: "OEBPS/img/a b#.png".into(),
            },
        ] {
            let locator = image.locator();
            let path = locator
                .strip_prefix("ito://com.atiinlabs.kavita/")
                .expect("plugin locator");
            assert_eq!(Image::parse(path).unwrap(), image, "{locator}");
        }
    }

    #[test]
    fn locators_are_canonical_and_carry_no_credential() {
        assert_eq!(
            Image::Page {
                chapter: 4,
                page: 2
            }
            .locator(),
            "ito://com.atiinlabs.kavita/api/Reader/image?chapterId=4&page=2&extractPdf=true"
        );
        assert_eq!(
            Image::BookResource {
                chapter: 18,
                file: "img/lighthouse.png".into()
            }
            .path(),
            "api/Book/18/book-resources?file=img%2Flighthouse.png"
        );
        for image in [
            Image::SeriesCover(1),
            Image::Page {
                chapter: 1,
                page: 1,
            },
        ] {
            assert!(!image.locator().to_ascii_lowercase().contains("apikey"));
        }
    }

    #[test]
    fn a_path_that_asks_for_more_than_an_image_is_refused() {
        for path in [
            "",
            "api/Image/series-cover",
            "api/Image/series-cover?seriesId=",
            "api/Image/series-cover?seriesId=1&apiKey=stolen",
            "api/Image/series-cover?apiKey=x&seriesId=1",
            "api/Image/series-cover?seriesId=1#x",
            "api/Image/series-cover?seriesId=-1",
            "api/Image/series-cover?seriesId=1.5",
            "api/Image/series-cover?seriesId=%31",
            "api/Image/series-cover?seriesid=1",
            "api/Image/library-cover?libraryId=1",
            "api/Account?x=1",
            "api/Reader/image?chapterId=1",
            "api/Reader/image?page=1&chapterId=1",
            "api/Reader/image?chapterId=1&page=1",
            "api/Reader/image?chapterId=1&page=1&extractPdf=false",
            "api/Reader/image?chapterId=1&page=1&extractPdf=true&apiKey=x",
            "api/Reader/pdf?chapterId=1",
            "api/Book/x/book-resources?file=a.png",
            "api/Book/1/book-resources",
            "api/Book/1/book-resources?file=a.png&apiKey=x",
            "api/Book/1/other?file=a.png",
            "//evil.test/api/Image/series-cover?seriesId=1",
            "https://evil.test/api/Image/series-cover?seriesId=1",
            "api/Image/series-cover?seriesId=1 ",
            "api/Image/series-cover?seriesId=1\n",
            "api/Image/series-cover?seriesId=99999999999999999999",
        ] {
            assert!(Image::parse(path).is_err(), "{path:?}");
        }
    }

    #[test]
    fn epub_resource_paths_stay_inside_the_book() {
        assert_eq!(
            Image::parse("api/Book/9/book-resources?file=OEBPS%2FImages%2Fa%20b.jpg").unwrap(),
            Image::BookResource {
                chapter: 9,
                file: "OEBPS/Images/a b.jpg".into()
            }
        );
        for file in [
            "",
            "..%2Fa.jpg",
            "a%2F..%2Fb.jpg",
            "a%2F.%2Fb.jpg",
            "%2Fa.jpg",
            "a%2F%2Fb.jpg",
            "a%5Cb.jpg",
            "a%00.jpg",
            "a%25b.jpg",
            "a%.jpg",
            "a%GG.jpg",
            "a%FF.jpg",
            "https%3A%2F%2Fevil.test%2Fa.jpg",
            "a\\b.jpg",
        ] {
            let path = format!("api/Book/9/book-resources?file={file}");
            assert!(Image::parse(&path).is_err(), "{file:?}");
        }
    }

    #[test]
    fn encoded_values_cannot_end_a_parameter() {
        let encoded = encode_component("a&b=c d/é");
        assert_eq!(encoded, "a%26b%3Dc%20d%2F%C3%A9");
        assert_eq!(decode_once(&encoded).unwrap(), "a&b=c d/é");
    }
}
