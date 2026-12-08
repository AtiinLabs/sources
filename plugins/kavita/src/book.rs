//! An EPUB page as Kavita renders it, converted to Ito's text reader.
//!
//! `GET /api/Book/{chapter}/book-page` returns one spine document as an HTML fragment. Block
//! elements become text pages in reading order, and an image becomes an image page that points
//! at the plugin's own locator for the book resource, so the page carries neither the server
//! nor the key Kavita wrote into the image's `src`. Text conversion keeps paragraphs and
//! preformatted whitespace, not the book's styles, scripting or interactive content.

use ito_rs::models::PageContent;
use ito_rs::{Error, Result};

use crate::host::{Host, TextMode};
use crate::image::{Image, decode_resource_path};

/// One piece of reading content: a run of text or an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Text(String),
    Image(Image),
}

impl Block {
    /// The reader page this block becomes.
    pub fn into_content(self) -> PageContent {
        match self {
            Block::Text(text) => PageContent::Text(text),
            Block::Image(image) => PageContent::Url(image.locator()),
        }
    }
}

fn invalid_document() -> Error {
    Error::Host("Unable to read EPUB document".into())
}

fn block(tag: &str) -> bool {
    matches!(
        tag,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "pre" | "li" | "blockquote" | "div"
    )
}

/// Everything in `<head>`, scripts, styles and templates is not reading content.
fn invisible(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "template" | "head")
}

/// Find a serialized tag's end without mistaking a quoted '>' for markup.
fn tag_end(markup: &str) -> Result<usize> {
    let mut quote = None;
    for (index, byte) in markup.bytes().enumerate().skip(1) {
        match (quote, byte) {
            (Some(active), current) if active == current => quote = None,
            (None, b'\'' | b'"') => quote = Some(byte),
            (None, b'>') => return Ok(index + 1),
            _ => {}
        }
    }
    Err(invalid_document())
}

/// Script and style contents are raw text and can contain '<' or '>' independently of markup.
/// Find their real closing tag before resuming ordinary tokenization.
fn raw_element_end(markup: &str, tag: &str) -> Result<usize> {
    let prefix = format!("</{tag}");
    let bytes = markup.as_bytes();
    for offset in 0..bytes.len() {
        let Some(candidate) = bytes.get(offset..offset + prefix.len()) else {
            break;
        };
        if candidate.eq_ignore_ascii_case(prefix.as_bytes())
            && bytes
                .get(offset + prefix.len())
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
        {
            return Ok(offset + tag_end(&markup[offset..])?);
        }
    }
    Err(invalid_document())
}

/// The value of attribute `name` in a serialized start tag, with `&amp;` read as `&`. Quoted
/// and unquoted values are understood; an attribute that merely ends in `name` (`data-src`) is
/// not a match.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let inner = tag
        .strip_prefix('<')?
        .trim_end_matches('>')
        .trim_end_matches('/');
    let mut rest = inner.trim_start();
    // The tag name.
    let end = rest.find(char::is_whitespace)?;
    rest = &rest[end..];
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let name_end = rest
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(rest.len());
        let (found, after) = rest.split_at(name_end);
        let after = after.trim_start();
        let (value, remaining) = match after.strip_prefix('=') {
            Some(value) => {
                let value = value.trim_start();
                match value.chars().next() {
                    Some(quote @ ('"' | '\'')) => {
                        let body = &value[1..];
                        let close = body.find(quote)?;
                        (Some(&body[..close]), &body[close + 1..])
                    }
                    _ => {
                        let close = value.find(char::is_whitespace).unwrap_or(value.len());
                        (Some(&value[..close]), &value[close..])
                    }
                }
            }
            None => (None, after),
        };
        if found.eq_ignore_ascii_case(name) {
            return value.map(|value| value.replace("&amp;", "&"));
        }
        rest = remaining;
    }
}

/// The resource an `<img>` or an SVG `<image>` points at, when it is one Kavita rewrote to
/// this chapter's `book-resources` endpoint. Anything else (a data URI, a third-party image,
/// another chapter's resource) is not fetched.
fn image_of(tag: &str, svg: bool, chapter: i64) -> Option<Image> {
    let source = if svg {
        attribute(tag, "href").or_else(|| attribute(tag, "xlink:href"))?
    } else {
        attribute(tag, "src")?
    };
    let (path, query) = source.split_once('?')?;
    let resource = path.to_ascii_lowercase();
    let owner = resource
        .rsplit_once("/api/book/")
        .and_then(|(_, rest)| rest.strip_suffix("/book-resources"))?;
    if owner.parse::<i64>().ok()? != chapter {
        return None;
    }
    // Only `file` is read: the `apiKey` Kavita wrote beside it is dropped here.
    let file = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("file="))?;
    let file = decode_resource_path(file).ok()?;
    Some(Image::BookResource { chapter, file })
}

/// Turns the pending text into a page, decoding its entities once.
fn flush(host: &impl Host, text: &mut String, mode: TextMode, out: &mut Vec<Block>) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    let raw = std::mem::take(text);
    let decoded = if raw.contains('&') {
        host.decode_entities(&raw, mode)?
    } else {
        raw
    };
    let decoded = match mode {
        TextMode::Preformatted => decoded,
        TextMode::Flowing => decoded.split_whitespace().collect::<Vec<_>>().join(" "),
    };
    if !decoded.trim().is_empty() {
        out.push(Block::Text(decoded));
    }
    Ok(())
}

fn mode_at(pre_depth: usize) -> TextMode {
    if pre_depth > 0 {
        TextMode::Preformatted
    } else {
        TextMode::Flowing
    }
}

/// Reader content for one rendered spine page of chapter `chapter`, in reading order.
///
/// A page with nothing readable is valid and gives nothing; the caller refuses only a book
/// with no content at all.
///
/// # Errors
///
/// Fails when the markup is unterminated, so a damaged page is never guessed at.
pub fn convert(host: &impl Host, html: &str, chapter: i64) -> Result<Vec<Block>> {
    let mut remaining = html;
    let mut out = Vec::new();
    let mut text = String::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut pre_depth = 0usize;
    while !remaining.is_empty() {
        if skipped
            .last()
            .is_some_and(|tag| matches!(tag.as_str(), "script" | "style"))
        {
            let active = skipped.pop().ok_or_else(invalid_document)?;
            let end = raw_element_end(remaining, &active)?;
            remaining = &remaining[end..];
            continue;
        }
        if !remaining.starts_with('<') {
            let end = remaining.find('<').unwrap_or(remaining.len());
            if skipped.is_empty() {
                text.push_str(&remaining[..end]);
            }
            remaining = &remaining[end..];
            continue;
        }
        if remaining.starts_with("<!--") {
            let end = remaining.find("-->").ok_or_else(invalid_document)? + 3;
            remaining = &remaining[end..];
            continue;
        }
        let end = tag_end(remaining)?;
        let serialized = &remaining[..end];
        remaining = &remaining[end..];
        let inside = serialized[1..serialized.len() - 1].trim();
        let closing = inside.starts_with('/');
        let tag = inside
            .trim_start_matches('/')
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if let Some(active) = skipped.last() {
            if closing && &tag == active {
                skipped.pop();
            } else if !closing && !inside.ends_with('/') && (invisible(&tag) || &tag == active) {
                skipped.push(tag);
            }
            continue;
        }
        if !closing && invisible(&tag) {
            if !inside.ends_with('/') {
                skipped.push(tag);
            }
            continue;
        }
        if block(&tag) {
            flush(host, &mut text, mode_at(pre_depth), &mut out)?;
        }
        if tag == "pre" {
            if closing {
                pre_depth = pre_depth.saturating_sub(1);
            } else {
                pre_depth += 1;
            }
        }
        if !closing && matches!(tag.as_str(), "img" | "image") {
            flush(host, &mut text, mode_at(pre_depth), &mut out)?;
            if let Some(image) = image_of(serialized, tag == "image", chapter) {
                out.push(Block::Image(image));
            }
        } else if !closing && matches!(tag.as_str(), "br" | "hr") {
            text.push(if pre_depth > 0 { '\n' } else { ' ' });
        }
    }
    flush(host, &mut text, mode_at(pre_depth), &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeHost;

    fn pages(html: &str) -> Vec<Block> {
        convert(&FakeHost::new(), html, 18).unwrap()
    }

    fn text(content: &str) -> Block {
        Block::Text(content.to_owned())
    }

    fn resource(chapter: i64, file: &str) -> Block {
        Block::Image(Image::BookResource {
            chapter,
            file: file.to_owned(),
        })
    }

    #[test]
    fn blocks_become_text_pages_in_reading_order() {
        assert_eq!(
            pages(
                r#"<div class=" "><h1>Chapter 1</h1><p>The harbor  was
 quiet.</p><p>Gulls.</p></div>"#
            ),
            [
                text("Chapter 1"),
                text("The harbor was quiet."),
                text("Gulls.")
            ]
        );
    }

    #[test]
    fn a_captured_book_page_reads_in_order() {
        assert_eq!(
            pages(crate::testing::fixtures::BOOK_PAGE_TEXT),
            [
                text("Chapter 1"),
                text("The harbor was quiet at dawn."),
                text("Gulls wheeled above the water.")
            ]
        );
    }

    #[test]
    fn inline_markup_stays_inside_its_paragraph() {
        assert_eq!(
            pages(
                r#"<p>A <em>quiet</em> <a kavita-page="1" href="javascript:void(0)">link</a> and text.</p>"#
            ),
            [text("A quiet link and text.")]
        );
    }

    #[test]
    fn entities_are_decoded_once() {
        assert_eq!(
            pages("<p>Fish &amp; chips &#8212; &mdash; &lt;b&gt;</p>"),
            [text("Fish & chips \u{2014} \u{2014} <b>")]
        );
    }

    #[test]
    fn preformatted_text_keeps_its_whitespace() {
        assert_eq!(
            pages("<pre>line one\n  line two</pre><p>after</p>"),
            [text("line one\n  line two"), text("after")]
        );
    }

    #[test]
    fn images_become_plugin_locators_without_the_key_kavita_wrote() {
        let content = pages(
            r#"<p>Before</p><p class="kavita-scale-width-container"><img alt="Lighthouse" src="//127.0.0.1:25601/api/book/18/book-resources?apiKey=SECRET-KEY&file=img%2Flighthouse.png" class="kavita-scale-width"></p><p>After</p>"#,
        );
        assert_eq!(
            content,
            [
                text("Before"),
                resource(18, "img/lighthouse.png"),
                text("After"),
            ]
        );
        assert!(!format!("{content:?}").contains("SECRET-KEY"));
    }

    #[test]
    fn svg_images_and_entity_encoded_urls_are_read_too() {
        let content = pages(
            r#"<svg><image xlink:href="/api/Book/18/book-resources?apiKey=K&amp;file=cover.jpg"/></svg>"#,
        );
        assert_eq!(content, [resource(18, "cover.jpg")]);
    }

    #[test]
    fn images_that_are_not_this_chapters_book_resources_are_not_followed() {
        for src in [
            "https://evil.test/a.png",
            "data:image/png;base64,AAAA",
            "//127.0.0.1:25601/api/book/99/book-resources?apiKey=K&file=a.png",
            "//127.0.0.1:25601/api/book/18/book-resources?apiKey=K&file=..%2Fa.png",
            "//127.0.0.1:25601/api/book/18/book-resources?apiKey=K",
            "//127.0.0.1:25601/api/Account?file=a.png",
        ] {
            assert_eq!(pages(&format!(r#"<p><img src="{src}"></p>"#)), [], "{src}");
        }
        // `data-src` is not `src`.
        assert_eq!(
            pages(r#"<img data-src="/api/book/18/book-resources?file=a.png">"#),
            []
        );
    }

    #[test]
    fn scripts_styles_comments_and_heads_are_not_content() {
        assert_eq!(
            pages(
                "<head><title>Ignored</title></head><style>p { content: '<p>'; }</style><script>if (a < b) { x = '<p>no</p>'; }</script><!-- <p>hidden</p> --><p>shown</p>"
            ),
            [text("shown")]
        );
    }

    #[test]
    fn a_quoted_angle_bracket_does_not_end_a_tag() {
        assert_eq!(pages(r#"<p title="a > b">kept</p>"#), [text("kept")]);
    }

    #[test]
    fn text_outside_any_block_is_still_read() {
        assert_eq!(
            pages("Loose text<br>after break"),
            [text("Loose text after break")]
        );
    }

    #[test]
    fn a_page_with_nothing_readable_is_empty_not_an_error() {
        assert_eq!(pages("<div class=\" \"> </div>"), []);
        assert_eq!(pages(""), []);
    }

    #[test]
    fn unterminated_markup_is_an_error_not_a_guess() {
        assert!(convert(&FakeHost::new(), "<p>ok</p><img src='x", 1).is_err());
        assert!(convert(&FakeHost::new(), "<script>never closed", 1).is_err());
    }

    #[test]
    fn attributes_are_found_by_exact_name() {
        let tag = r#"<img alt='a "quoted" b' data-src=wrong src=right.png>"#;
        assert_eq!(attribute(tag, "src").as_deref(), Some("right.png"));
        assert_eq!(attribute(tag, "alt").as_deref(), Some(r#"a "quoted" b"#));
        assert_eq!(attribute(tag, "title"), None);
        assert_eq!(attribute("<img>", "src"), None);
    }
}
