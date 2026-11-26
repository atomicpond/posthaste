use anyhow::{Context, Result};
use rusqlite::{params_from_iter, Connection, OptionalExtension};
use serde::Serialize;

use crate::schema::{
    format_timestamp, header_variants, like_contains, parse_id_token, require_messages, IdToken,
    Schema,
};

#[derive(Debug, Clone, Serialize)]
pub struct Mailbox {
    pub id: i64,
    pub url: String,
    pub account: Option<String>,
    pub name: Option<String>,
    pub total: i64,
    pub unread: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub id: i64,
    pub subject: String,
    pub sender_name: Option<String>,
    pub sender_address: Option<String>,
    pub date: Option<String>,
    pub mailbox: Option<String>,
    pub read: bool,
    pub flagged: bool,
    pub deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id_header: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SenderGroup {
    pub sender_address: String,
    pub sender_name: Option<String>,
    pub count: i64,
    pub unread: i64,
    pub latest: Option<String>,
    pub sample_subject: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ListOptions {
    pub unread: bool,
    pub mailbox: Option<String>,
    pub sender: Option<String>,
    pub subject: Option<String>,
    pub limit: usize,
    pub include_deleted: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SenderOptions {
    pub unread: bool,
    pub mailbox: Option<String>,
    pub limit: usize,
    pub min_count: i64,
    pub include_deleted: bool,
}

impl Default for ListOptions {
    fn default() -> Self {
        Self {
            unread: false,
            mailbox: None,
            sender: None,
            subject: None,
            limit: 50,
            include_deleted: false,
        }
    }
}

pub fn list_mailboxes(conn: &Connection) -> Result<Vec<Mailbox>> {
    let schema = require_messages(conn)?;
    if !schema.has_table("mailboxes") {
        anyhow::bail!("Envelope Index is missing a mailboxes table");
    }

    let sql = format!(
        "SELECT mb.ROWID, COALESCE(mb.url, ''), {total}, {unread}
         FROM mailboxes mb
         ORDER BY mb.url",
        total = schema.mailbox_total_expr(),
        unread = schema.mailbox_unread_expr(),
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| {
        let id: i64 = row.get(0)?;
        let url: String = row.get(1)?;
        let total: i64 = row.get(2)?;
        let unread: i64 = row.get(3)?;
        let (account, name) = parse_mailbox_url(&url);
        Ok(Mailbox {
            id,
            url,
            account,
            name,
            total,
            unread,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .context("failed to list mailboxes")
}

pub fn list_messages(conn: &Connection, opts: &ListOptions) -> Result<Vec<Message>> {
    let schema = require_messages(conn)?;
    let (where_sql, params) = message_filters(&schema, opts)?;
    let sql = format!(
        "SELECT
            m.ROWID,
            {subject},
            {sender_name},
            {sender_address},
            {date},
            {mailbox},
            {read},
            {flagged},
            {deleted},
            {remote_id},
            {message_id},
            {message_id_header}
         FROM messages m
         {subject_join}
         {sender_join}
         {mailbox_join}
         {global_join}
         {where_sql}
         ORDER BY {date} DESC
         LIMIT ?",
        subject = schema.subject_select(),
        sender_name = schema.sender_name_expr(),
        sender_address = schema.sender_address_expr(),
        date = schema.date_expr(),
        mailbox = schema.mailbox_url_expr(),
        read = schema.read_expr(),
        flagged = schema.flagged_expr(),
        deleted = schema.deleted_expr(),
        remote_id = schema.remote_id_expr(),
        message_id = schema.message_id_expr(),
        message_id_header = schema.message_id_header_expr(),
        subject_join = schema.subject_join(),
        sender_join = schema.sender_join(),
        mailbox_join = schema.mailbox_join(),
        global_join = schema.global_data_join(),
    );

    let mut values: Vec<Box<dyn rusqlite::ToSql>> = params;
    values.push(Box::new(opts.limit as i64));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter().map(|p| p.as_ref())), |row| {
        Ok(message_from_row(row)?)
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .context("failed to list messages")
}

pub fn list_senders(conn: &Connection, opts: &SenderOptions) -> Result<Vec<SenderGroup>> {
    let schema = require_messages(conn)?;
    if !schema.has_table("addresses") || !schema.has_column("messages", "sender") {
        anyhow::bail!("Envelope Index has no sender addresses to group");
    }

    let list_opts = ListOptions {
        unread: opts.unread,
        mailbox: opts.mailbox.clone(),
        sender: None,
        subject: None,
        limit: usize::MAX,
        include_deleted: opts.include_deleted,
    };
    let (where_sql, params) = message_filters(&schema, &list_opts)?;
    let sql = format!(
        "SELECT
            sender_address,
            sender_name,
            cnt,
            unread_count,
            latest,
            sample_subject
         FROM (
            SELECT
                {sender_address} AS sender_address,
                {sender_name} AS sender_name,
                COUNT(*) OVER (PARTITION BY LOWER({sender_address})) AS cnt,
                SUM(CASE WHEN ({read}) != 0 THEN 0 ELSE 1 END)
                    OVER (PARTITION BY LOWER({sender_address})) AS unread_count,
                MAX({date}) OVER (PARTITION BY LOWER({sender_address})) AS latest,
                {subject} AS sample_subject,
                {date} AS sort_date,
                ROW_NUMBER() OVER (
                    PARTITION BY LOWER({sender_address})
                    ORDER BY {date} DESC
                ) AS rn
            FROM messages m
            {subject_join}
            {sender_join}
            {mailbox_join}
            {global_join}
            {where_sql}
         )
         WHERE rn = 1 AND sender_address IS NOT NULL AND sender_address != '' AND cnt >= ?
         ORDER BY cnt DESC, latest DESC
         LIMIT ?",
        sender_address = schema.sender_address_expr(),
        sender_name = schema.sender_name_expr(),
        read = schema.read_expr(),
        date = schema.date_expr(),
        subject = schema.subject_select(),
        subject_join = schema.subject_join(),
        sender_join = schema.sender_join(),
        mailbox_join = schema.mailbox_join(),
        global_join = schema.global_data_join(),
    );

    let mut values: Vec<Box<dyn rusqlite::ToSql>> = params;
    values.push(Box::new(opts.min_count));
    values.push(Box::new(opts.limit as i64));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter().map(|p| p.as_ref())), |row| {
        let latest: Option<i64> = row.get(4)?;
        Ok(SenderGroup {
            sender_address: row.get(0)?,
            sender_name: empty_to_none(row.get::<_, Option<String>>(1)?),
            count: row.get(2)?,
            unread: row.get(3)?,
            latest: format_timestamp(latest),
            sample_subject: empty_to_none(row.get::<_, Option<String>>(5)?),
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .context("failed to group senders")
}

pub fn lookup_message(conn: &Connection, id: &str) -> Result<Option<Message>> {
    let schema = require_messages(conn)?;
    let mut clauses = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    match parse_id_token(id) {
        IdToken::Numeric(n) => {
            clauses.push("m.ROWID = ?".to_string());
            params.push(Box::new(n));
            if schema.has_column("messages", "remote_id") {
                clauses.push("m.remote_id = ?".to_string());
                params.push(Box::new(n));
            }
            if schema.has_column("messages", "message_id") {
                clauses.push("m.message_id = ?".to_string());
                params.push(Box::new(n));
            }
        }
        IdToken::Header(header) => {
            if schema.has_table("message_global_data")
                && schema.has_column("message_global_data", "message_id_header")
            {
                for variant in header_variants(header) {
                    clauses.push("g.message_id_header = ?".to_string());
                    params.push(Box::new(variant));
                }
            } else {
                anyhow::bail!("this Envelope Index has no RFC Message-ID column to look up {id}");
            }
        }
    }

    let sql = format!(
        "SELECT
            m.ROWID,
            {subject},
            {sender_name},
            {sender_address},
            {date},
            {mailbox},
            {read},
            {flagged},
            {deleted},
            {remote_id},
            {message_id},
            {message_id_header}
         FROM messages m
         {subject_join}
         {sender_join}
         {mailbox_join}
         {global_join}
         WHERE {where_sql}
         LIMIT 1",
        subject = schema.subject_select(),
        sender_name = schema.sender_name_expr(),
        sender_address = schema.sender_address_expr(),
        date = schema.date_expr(),
        mailbox = schema.mailbox_url_expr(),
        read = schema.read_expr(),
        flagged = schema.flagged_expr(),
        deleted = schema.deleted_expr(),
        remote_id = schema.remote_id_expr(),
        message_id = schema.message_id_expr(),
        message_id_header = schema.message_id_header_expr(),
        subject_join = schema.subject_join(),
        sender_join = schema.sender_join(),
        mailbox_join = schema.mailbox_join(),
        global_join = schema.global_data_join(),
        where_sql = clauses.join(" OR "),
    );

    let mut stmt = conn.prepare(&sql)?;
    let message = stmt
        .query_row(params_from_iter(params.iter().map(|p| p.as_ref())), |row| {
            message_from_row(row)
        })
        .optional()
        .context("failed to look up message")?;
    Ok(message)
}

pub fn messages_for_write(
    conn: &Connection,
    id: Option<&str>,
    sender: Option<&str>,
    mailbox: Option<&str>,
) -> Result<Vec<Message>> {
    if id.is_none() && sender.is_none() {
        anyhow::bail!("provide --id or --sender");
    }
    if let Some(id) = id {
        match lookup_message(conn, id)? {
            Some(message) => {
                if let Some(filter) = mailbox {
                    if !mailbox_matches(message.mailbox.as_deref(), filter) {
                        return Ok(Vec::new());
                    }
                }
                Ok(vec![message])
            }
            None => Ok(Vec::new()),
        }
    } else {
        list_messages(
            conn,
            &ListOptions {
                unread: false,
                mailbox: mailbox.map(ToOwned::to_owned),
                sender: sender.map(ToOwned::to_owned),
                subject: None,
                limit: 10_000,
                include_deleted: false,
            },
        )
    }
}

fn message_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    let date: Option<i64> = row.get(4)?;
    Ok(Message {
        id: row.get(0)?,
        subject: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        sender_name: empty_to_none(row.get::<_, Option<String>>(2)?),
        sender_address: empty_to_none(row.get::<_, Option<String>>(3)?),
        date: format_timestamp(date),
        mailbox: empty_to_none(row.get::<_, Option<String>>(5)?),
        read: int_bool(row.get(6)?),
        flagged: int_bool(row.get(7)?),
        deleted: int_bool(row.get(8)?),
        remote_id: row.get(9)?,
        message_id: row.get(10)?,
        message_id_header: empty_to_none(row.get::<_, Option<String>>(11)?),
    })
}

fn int_bool(value: i64) -> bool {
    value != 0
}

fn empty_to_none(value: Option<String>) -> Option<String> {
    value.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn message_filters(
    schema: &Schema,
    opts: &ListOptions,
) -> Result<(String, Vec<Box<dyn rusqlite::ToSql>>)> {
    let mut clauses = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

    if !opts.include_deleted {
        clauses.push(format!("({}) = 0", schema.deleted_expr()));
    }
    if opts.unread {
        clauses.push(format!("({}) = 0", schema.read_expr()));
    }
    if let Some(mailbox) = &opts.mailbox {
        if schema.has_table("mailboxes") {
            clauses.push("mb.url LIKE ? ESCAPE '\\'".to_string());
            params.push(Box::new(like_contains(mailbox)));
        }
    }
    if let Some(sender) = &opts.sender {
        if schema.has_table("addresses") {
            clauses
                .push("(a.address LIKE ? ESCAPE '\\' OR a.comment LIKE ? ESCAPE '\\')".to_string());
            let pattern = like_contains(sender);
            params.push(Box::new(pattern.clone()));
            params.push(Box::new(pattern));
        }
    }
    if let Some(subject) = &opts.subject {
        let expr = schema.subject_select();
        clauses.push(format!("{expr} LIKE ? ESCAPE '\\'"));
        params.push(Box::new(like_contains(subject)));
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    Ok((where_sql, params))
}

pub fn parse_mailbox_url(url: &str) -> (Option<String>, Option<String>) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return (None, None);
    }
    let rest = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let (account, path) = match rest.split_once('/') {
        Some((account, path)) => (account, Some(path)),
        None => (rest, None),
    };
    let account = if account.is_empty() {
        None
    } else {
        Some(account.to_string())
    };
    let name = path.map(urlencoding_loose).filter(|s| !s.is_empty());
    (account, name)
}

fn urlencoding_loose(path: &str) -> String {
    let mut out = String::new();
    let bytes = path.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(value) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(value as char);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn mailbox_matches(url: Option<&str>, filter: &str) -> bool {
    url.is_some_and(|url| url.to_lowercase().contains(&filter.to_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_imap_mailbox_urls() {
        let (account, name) = parse_mailbox_url("imap://am@imap.mail.me.com/INBOX");
        assert_eq!(account.as_deref(), Some("am@imap.mail.me.com"));
        assert_eq!(name.as_deref(), Some("INBOX"));

        let (account, name) = parse_mailbox_url("imap://user@gmail.com/[Gmail]/Sent%20Mail");
        assert_eq!(account.as_deref(), Some("user@gmail.com"));
        assert_eq!(name.as_deref(), Some("[Gmail]/Sent Mail"));
    }
}
