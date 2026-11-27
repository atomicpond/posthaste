use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use mailparse::{parse_mail, MailHeaderMap, ParsedMail};
use serde::Serialize;

use crate::db::Message;

const BODY_LIMIT: usize = 32_768;

#[derive(Debug, Clone, Serialize)]
pub struct ReadMessage {
    #[serde(flatten)]
    pub message: Message,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_unsubscribe: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_unsubscribe_post: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub body_truncated: bool,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedMailData {
    pub subject: Option<String>,
    pub sender_name: Option<String>,
    pub sender_address: Option<String>,
    pub date: Option<String>,
    pub message_id_header: Option<String>,
    pub list_unsubscribe: Option<String>,
    pub list_unsubscribe_post: Option<String>,
    pub body: Option<String>,
    pub body_truncated: bool,
}

pub fn parse_emlx_file(path: &Path) -> Result<ParsedMailData> {
    let bytes = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    parse_emlx(&bytes)
}

pub fn parse_emlx(bytes: &[u8]) -> Result<ParsedMailData> {
    parse_rfc822(&extract_rfc822(bytes)?)
}

pub fn extract_rfc822(bytes: &[u8]) -> Result<Vec<u8>> {
    let Some(newline) = bytes.iter().position(|&b| b == b'\n') else {
        return Ok(bytes.to_vec());
    };
    let first_line = std::str::from_utf8(&bytes[..newline]).unwrap_or("").trim();
    if let Ok(len) = first_line.parse::<usize>() {
        let start = newline + 1;
        let end = (start + len).min(bytes.len());
        return Ok(bytes[start..end].to_vec());
    }
    Ok(bytes.to_vec())
}

pub fn parse_rfc822(bytes: &[u8]) -> Result<ParsedMailData> {
    let mail = parse_mail(bytes).context("failed to parse RFC 822 message")?;
    let headers = mail.headers.as_slice();
    let (sender_name, sender_address) = parse_from(headers.get_first_value("From").as_deref());
    let (body, body_truncated) = extract_body(&mail);
    Ok(ParsedMailData {
        subject: headers.get_first_value("Subject"),
        sender_name,
        sender_address,
        date: headers.get_first_value("Date"),
        message_id_header: headers.get_first_value("Message-ID"),
        list_unsubscribe: filter_unsubscribe(joined_header(headers, "List-Unsubscribe").as_deref()),
        list_unsubscribe_post: joined_header(headers, "List-Unsubscribe-Post"),
        body,
        body_truncated,
    })
}

pub fn merge_read(
    mut message: Message,
    parsed: ParsedMailData,
    source: &str,
    path: Option<&Path>,
) -> ReadMessage {
    if message.subject.is_empty() {
        if let Some(subject) = &parsed.subject {
            message.subject = subject.clone();
        }
    }
    if message.sender_name.is_none() {
        message.sender_name = parsed.sender_name.clone();
    }
    if message.sender_address.is_none() {
        message.sender_address = parsed.sender_address.clone();
    }
    if message.message_id_header.is_none() {
        message.message_id_header = parsed.message_id_header.clone();
    }
    ReadMessage {
        message,
        list_unsubscribe: parsed.list_unsubscribe,
        list_unsubscribe_post: parsed.list_unsubscribe_post,
        body: parsed.body,
        body_truncated: parsed.body_truncated,
        source: source.to_string(),
        path: path.map(|p| p.display().to_string()),
    }
}

fn joined_header(headers: &(impl MailHeaderMap + ?Sized), name: &str) -> Option<String> {
    let values = headers.get_all_values(name);
    if values.is_empty() {
        None
    } else {
        Some(values.join(" "))
    }
}

pub fn filter_unsubscribe(value: Option<&str>) -> Option<String> {
    let value = value?;
    let mut kept = Vec::new();
    for token in value.split(',') {
        let token = token.trim().trim_matches(['<', '>', '"']).trim();
        let lower = token.to_ascii_lowercase();
        if lower.starts_with("https:") || lower.starts_with("http:") || lower.starts_with("mailto:")
        {
            kept.push(token.to_string());
        }
    }
    if kept.is_empty() {
        None
    } else {
        Some(kept.join(", "))
    }
}

fn parse_from(from: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(from) = from else {
        return (None, None);
    };
    if let Ok(list) = mailparse::addrparse(from) {
        for addr in list.iter() {
            match addr {
                mailparse::MailAddr::Single(single) => {
                    let name = single
                        .display_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    let address = Some(single.addr.clone()).filter(|s| !s.is_empty());
                    return (name, address);
                }
                mailparse::MailAddr::Group(group) => {
                    if let Some(single) = group.addrs.first() {
                        let name = single
                            .display_name
                            .as_deref()
                            .or(Some(group.group_name.as_str()))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                        return (name, Some(single.addr.clone()));
                    }
                }
            }
        }
    }
    (None, Some(from.trim().to_string()))
}

fn extract_body(mail: &ParsedMail<'_>) -> (Option<String>, bool) {
    if let Some(text) = first_part(mail, "text/plain") {
        return truncate(&text);
    }
    if let Some(html) = first_part(mail, "text/html") {
        return truncate(&strip_html(&html));
    }
    if is_attachment(mail) {
        return (None, false);
    }
    match mail.get_body() {
        Ok(body) if !body.trim().is_empty() => truncate(&body),
        _ => (None, false),
    }
}

fn first_part(mail: &ParsedMail<'_>, ctype: &str) -> Option<String> {
    if !is_attachment(mail) && mail.ctype.mimetype.eq_ignore_ascii_case(ctype) {
        if let Ok(body) = mail.get_body() {
            if !body.trim().is_empty() {
                return Some(body);
            }
        }
    }
    for part in &mail.subparts {
        if let Some(found) = first_part(part, ctype) {
            return Some(found);
        }
    }
    None
}

fn is_attachment(mail: &ParsedMail<'_>) -> bool {
    mail.get_content_disposition().disposition == mailparse::DispositionType::Attachment
}

fn truncate(text: &str) -> (Option<String>, bool) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return (None, false);
    }
    if trimmed.chars().count() > BODY_LIMIT {
        let clipped: String = trimmed.chars().take(BODY_LIMIT).collect();
        (Some(clipped), true)
    } else {
        (Some(trimmed.to_string()), false)
    }
}

/// Block-level tags; emit a separator so adjacent text is not joined.
const BREAKING_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "br",
    "caption",
    "dd",
    "div",
    "dl",
    "dt",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "ul",
];

fn strip_html(html: &str) -> String {
    let stripped = drop_blocks(&drop_blocks(html, "script"), "style");
    let stripped = drop_blocks(&stripped, "head");
    let mut out = String::with_capacity(stripped.len());
    let mut tag: Option<String> = None;
    for ch in stripped.chars() {
        match (&mut tag, ch) {
            (None, '<') => tag = Some(String::new()),
            (None, _) => out.push(ch),
            (Some(inner), '>') => {
                if is_breaking_tag(inner) {
                    out.push('\n');
                }
                tag = None;
            }
            (Some(inner), _) => inner.push(ch),
        }
    }
    collapse_ws(&decode_entities(&out))
}

fn is_breaking_tag(inner: &str) -> bool {
    let name: String = inner
        .trim_start()
        .trim_start_matches('/')
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    BREAKING_TAGS.contains(&name.as_str())
}

/// Index of `pattern` (e.g. `<head` or `</head`) at or after `from`, matching a whole tag name so `<head` does not match `<header>`.
fn find_tag(lower: &str, from: usize, pattern: &str) -> Option<usize> {
    let mut at = from;
    while let Some(rel) = lower[at..].find(pattern) {
        let start = at + rel;
        let end = start + pattern.len();
        match lower.as_bytes().get(end) {
            None => return Some(start),
            Some(b) if *b == b'>' || *b == b'/' || b.is_ascii_whitespace() => return Some(start),
            Some(_) => at = end,
        }
    }
    None
}

/// Removes every `<tag>...</tag>` block, including its content.
/// Unclosed `script`/`style` swallow the rest of the document. Unclosed `head`
/// ends at `<body`, or at the end of the opening tag if there is no body.
fn drop_blocks(input: &str, tag: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(start) = find_tag(&lower, i, &open) {
        out.push_str(&input[i..start]);
        let after_open = start + open.len();
        let closed = find_tag(&lower, after_open, &close)
            .and_then(|close_at| input[close_at..].find('>').map(|gt| close_at + gt + 1));
        i = match closed {
            Some(next) => next,
            None if tag == "head" => find_tag(&lower, after_open, "<body")
                .or_else(|| input[after_open..].find('>').map(|gt| after_open + gt + 1))
                .unwrap_or(input.len()),
            None => input.len(),
        };
    }
    out.push_str(&input[i..]);
    out
}

fn decode_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find(';') {
            let entity = &after[..end];
            if let Some(ch) = decode_entity(entity) {
                out.push(ch);
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "nbsp" => Some('\u{00A0}'),
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" | "#39" => Some('\''),
        other => {
            if let Some(hex) = other
                .strip_prefix("#x")
                .or_else(|| other.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(num) = other.strip_prefix('#') {
                num.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                None
            }
        }
    }
}

fn collapse_ws(input: &str) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            prev_space = false;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_emlx() -> Vec<u8> {
        let rfc = concat!(
            "From: Alice Example <alice@example.com>\r\n",
            "Subject: Hello world\r\n",
            "Message-ID: <abc123@example.com>\r\n",
            "Date: Tue, 25 Nov 2025 12:00:00 +0000\r\n",
            "List-Unsubscribe: <mailto:unsub@example.com>, <https://example.com/unsub>, <ftp://bad.example/x>\r\n",
            "List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"BOUND\"\r\n",
            "\r\n",
            "--BOUND\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "\r\n",
            "Plain body here.\r\n",
            "--BOUND\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<html><body><p>HTML body</p></body></html>\r\n",
            "--BOUND--\r\n",
        );
        let mut out = format!("{}\n", rfc.len()).into_bytes();
        out.extend_from_slice(rfc.as_bytes());
        out.extend_from_slice(
            b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist><dict></dict></plist>\n",
        );
        out
    }

    #[test]
    fn parses_emlx_headers_and_plain_body() {
        let parsed = parse_emlx(&sample_emlx()).unwrap();
        assert_eq!(parsed.subject.as_deref(), Some("Hello world"));
        assert_eq!(parsed.sender_name.as_deref(), Some("Alice Example"));
        assert_eq!(parsed.sender_address.as_deref(), Some("alice@example.com"));
        assert_eq!(
            parsed.message_id_header.as_deref(),
            Some("<abc123@example.com>")
        );
        assert_eq!(
            parsed.list_unsubscribe.as_deref(),
            Some("mailto:unsub@example.com, https://example.com/unsub")
        );
        assert_eq!(
            parsed.list_unsubscribe_post.as_deref(),
            Some("List-Unsubscribe=One-Click")
        );
        assert_eq!(parsed.body.as_deref(), Some("Plain body here."));
        assert!(!parsed.body_truncated);
    }

    #[test]
    fn strips_style_head_entities_and_unclosed_script() {
        let rfc = concat!(
            "From: bob@example.com\r\n",
            "Subject: HTML only\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<html><head><title>Ignore</title><style>body{color:red}</style></head>",
            "<script>ignored()",
        );
        let parsed = parse_rfc822(rfc.as_bytes()).unwrap();
        assert!(parsed.body.is_none() || !parsed.body.unwrap().contains("ignored"));

        let rfc = concat!(
            "From: bob@example.com\r\n",
            "Subject: HTML only\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<html><head><style>p{}</style></head>",
            "<script>ignored()</script><p>Hello&nbsp;world &#233; &#xE9;</p></html>\r\n",
        );
        let parsed = parse_rfc822(rfc.as_bytes()).unwrap();
        assert_eq!(parsed.body.as_deref(), Some("Hello world é é"));
    }

    #[test]
    fn strip_html_separates_block_level_text() {
        assert_eq!(
            strip_html("<p>Hello</p><p>World</p><table><tr><td>Total</td><td>$5</td></tr></table>"),
            "Hello World Total $5"
        );
        assert_eq!(
            strip_html("one<br>two<BR/>three<div>four</div>five"),
            "one two three four five"
        );
        // Inline tags must not split a word.
        assert_eq!(
            strip_html("<p>Hel<b>lo</b> <a href=\"x\">wor</a>ld</p>"),
            "Hello world"
        );
    }

    #[test]
    fn drop_blocks_matches_whole_tag_names_only() {
        assert_eq!(
            strip_html(
                "<html><head></head><body><header>Your order shipped</header><p>Details</p></body></html>"
            ),
            "Your order shipped Details"
        );
        assert_eq!(
            drop_blocks("<header>keep</header><HEAD lang=en>drop</HEAD >x", "head"),
            "<header>keep</header>x"
        );
        assert_eq!(
            drop_blocks("a<style>p{}</style>b<styles>c</styles>", "style"),
            "ab<styles>c</styles>"
        );
    }

    #[test]
    fn unclosed_head_keeps_the_body() {
        assert_eq!(
            strip_html("<html><head><meta charset=utf-8><body><p>Hello</p></body></html>"),
            "Hello"
        );
        assert_eq!(strip_html("<head><p>Hello</p>"), "Hello");
        // Unclosed script/style swallow the rest, as in a browser.
        assert_eq!(strip_html("<p>Hi</p><script>ignored()"), "Hi");
        assert_eq!(strip_html("<p>Hi</p><style>p{color:red}"), "Hi");
    }

    #[test]
    fn skips_attachment_parts() {
        let rfc = concat!(
            "From: a@b.com\r\n",
            "Subject: files\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=\"BOUND\"\r\n",
            "\r\n",
            "--BOUND\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "Content-Disposition: attachment; filename=\"note.txt\"\r\n",
            "\r\n",
            "SECRET ATTACHMENT\r\n",
            "--BOUND\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "\r\n",
            "Visible body\r\n",
            "--BOUND--\r\n",
        );
        let parsed = parse_rfc822(rfc.as_bytes()).unwrap();
        assert_eq!(parsed.body.as_deref(), Some("Visible body"));
    }

    #[test]
    fn extracts_rfc822_using_byte_count() {
        let rfc = b"Subject: x\r\n\r\nHi";
        let mut bytes = format!("{}\n", rfc.len()).into_bytes();
        bytes.extend_from_slice(rfc);
        bytes.extend_from_slice(b"NOT-PART-OF-MESSAGE");
        let extracted = extract_rfc822(&bytes).unwrap();
        assert_eq!(extracted, rfc);
    }

    #[test]
    fn rejects_non_web_unsubscribe_schemes() {
        assert_eq!(
            filter_unsubscribe(Some("<ftp://x>, <https://ok.example/u>")),
            Some("https://ok.example/u".into())
        );
        assert_eq!(filter_unsubscribe(Some("<javascript:alert(1)>")), None);
    }
}
