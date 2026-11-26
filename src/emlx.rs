use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use mailparse::{parse_mail, MailHeaderMap};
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

#[derive(Debug, Clone)]
pub struct ParsedMail {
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

pub fn parse_emlx_file(path: &Path) -> Result<ParsedMail> {
    let bytes = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    parse_emlx(&bytes)
}

pub fn parse_emlx(bytes: &[u8]) -> Result<ParsedMail> {
    let rfc822 = extract_rfc822(bytes)?;
    parse_rfc822(&rfc822)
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

pub fn parse_rfc822(bytes: &[u8]) -> Result<ParsedMail> {
    let mail = parse_mail(bytes).context("failed to parse RFC 822 message")?;
    let headers = &mail.headers;
    let subject = headers.get_first_value("Subject");
    let (sender_name, sender_address) = parse_from(headers.get_first_value("From").as_deref());
    let date = headers.get_first_value("Date");
    let message_id_header = headers.get_first_value("Message-ID");
    let list_unsubscribe = joined_header(headers.as_slice(), "List-Unsubscribe");
    let list_unsubscribe_post = joined_header(headers.as_slice(), "List-Unsubscribe-Post");
    let (body, body_truncated) = extract_body(&mail);
    Ok(ParsedMail {
        subject,
        sender_name,
        sender_address,
        date,
        message_id_header,
        list_unsubscribe,
        list_unsubscribe_post,
        body,
        body_truncated,
    })
}

pub fn merge_read(
    message: Message,
    parsed: ParsedMail,
    source: &str,
    path: Option<&Path>,
) -> ReadMessage {
    let mut message = message;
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

fn joined_header(headers: &(impl mailparse::MailHeaderMap + ?Sized), name: &str) -> Option<String> {
    let values = headers.get_all_values(name);
    if values.is_empty() {
        None
    } else {
        Some(values.join(" "))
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

fn extract_body(mail: &mailparse::ParsedMail<'_>) -> (Option<String>, bool) {
    if let Some(text) = first_part(mail, "text/plain") {
        return truncate(&text);
    }
    if let Some(html) = first_part(mail, "text/html") {
        return truncate(&strip_html(&html));
    }
    match mail.get_body() {
        Ok(body) if !body.trim().is_empty() => truncate(&body),
        _ => (None, false),
    }
}

fn first_part(mail: &mailparse::ParsedMail<'_>, ctype: &str) -> Option<String> {
    if mail.ctype.mimetype.eq_ignore_ascii_case(ctype) {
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

fn strip_html(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    let mut in_tag = false;
    while i < html.len() {
        if lower[i..].starts_with("<script") {
            if let Some(rel) = lower[i..].find("</script") {
                if let Some(gt) = html[i + rel..].find('>') {
                    i = i + rel + gt + 1;
                    in_tag = false;
                    continue;
                }
            }
            break;
        }
        let ch = html[i..].chars().next().unwrap();
        if ch == '<' {
            in_tag = true;
            i += ch.len_utf8();
            continue;
        }
        if ch == '>' && in_tag {
            in_tag = false;
            i += 1;
            continue;
        }
        if !in_tag {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    collapse_ws(&html_entities(&out))
}

fn html_entities(input: &str) -> String {
    input
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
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
            "List-Unsubscribe: <mailto:unsub@example.com>, <https://example.com/unsub>\r\n",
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
            Some("<mailto:unsub@example.com>, <https://example.com/unsub>")
        );
        assert_eq!(
            parsed.list_unsubscribe_post.as_deref(),
            Some("List-Unsubscribe=One-Click")
        );
        assert_eq!(parsed.body.as_deref(), Some("Plain body here."));
        assert!(!parsed.body_truncated);
    }

    #[test]
    fn strips_html_when_no_plain_part() {
        let rfc = concat!(
            "From: bob@example.com\r\n",
            "Subject: HTML only\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<html><script>ignored()</script><p>Hello&nbsp;world</p></html>\r\n",
        );
        let parsed = parse_rfc822(rfc.as_bytes()).unwrap();
        assert_eq!(parsed.body.as_deref(), Some("Hello world"));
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
}
