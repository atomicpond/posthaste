use anyhow::{bail, Context, Result};
use rusqlite::{params_from_iter, Connection, OptionalExtension};
use serde::Serialize;

use crate::paths::{
    mailbox_kind, mailbox_path_matches, parse_mailbox_url, MailboxKind, MailboxRef,
};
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mailbox_path: Option<String>,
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

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedDestination {
    pub account: String,
    pub path: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct ListOptions {
    pub unread: bool,
    pub mailbox: Option<String>,
    pub sender: Option<String>,
    pub from_exact: Option<String>,
    pub domain: Option<String>,
    pub subject: Option<String>,
    pub limit: usize,
    pub include_deleted: bool,
}

impl Default for ListOptions {
    fn default() -> Self {
        Self {
            unread: false,
            mailbox: None,
            sender: None,
            from_exact: None,
            domain: None,
            subject: None,
            limit: 50,
            include_deleted: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SenderOptions {
    pub unread: bool,
    pub mailbox: Option<String>,
    pub sender: Option<String>,
    pub from_exact: Option<String>,
    pub domain: Option<String>,
    pub limit: usize,
    pub min_count: i64,
    pub include_deleted: bool,
}

impl Default for SenderOptions {
    fn default() -> Self {
        Self {
            unread: false,
            mailbox: None,
            sender: None,
            from_exact: None,
            domain: None,
            limit: 50,
            min_count: 1,
            include_deleted: false,
        }
    }
}

pub fn list_mailboxes(conn: &Connection) -> Result<Vec<Mailbox>> {
    let schema = require_messages(conn)?;
    if !schema.has_table("mailboxes") {
        bail!("Envelope Index is missing a mailboxes table");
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
        let parsed = parse_mailbox_url(&url);
        Ok(Mailbox {
            id,
            url,
            account: parsed.account,
            name: parsed.path,
            total,
            unread,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .context("failed to list mailboxes")
}

pub fn list_messages(conn: &Connection, opts: &ListOptions) -> Result<Vec<Message>> {
    let schema = require_messages(conn)?;
    let (where_sql, params) = message_filters(conn, &schema, opts)?;
    let sql = format!(
        "{select}
         {where_sql}
         ORDER BY {date} DESC
         LIMIT ?",
        select = schema.message_select()?,
        date = schema.date_expr(),
    );
    let mut values = params;
    values.push(Box::new(opts.limit as i64));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter().map(|p| p.as_ref())), |row| {
        message_from_row(row)
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .context("failed to list messages")
}

pub fn list_senders(conn: &Connection, opts: &SenderOptions) -> Result<Vec<SenderGroup>> {
    let schema = require_messages(conn)?;
    if !schema.has_table("addresses") || !schema.has_column("messages", "sender") {
        bail!("Envelope Index has no sender addresses to group");
    }
    let list_opts = ListOptions {
        unread: opts.unread,
        mailbox: opts.mailbox.clone(),
        sender: opts.sender.clone(),
        from_exact: opts.from_exact.clone(),
        domain: opts.domain.clone(),
        subject: None,
        limit: opts.limit,
        include_deleted: opts.include_deleted,
    };
    let (where_sql, params) = message_filters(conn, &schema, &list_opts)?;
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
        read = schema.read_expr()?,
        date = schema.date_expr(),
        subject = schema.subject_select(),
        subject_join = schema.subject_join(),
        sender_join = schema.sender_join(),
        mailbox_join = schema.mailbox_join(),
        global_join = schema.global_data_join(),
    );
    let mut values = params;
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
    match parse_id_token(id) {
        IdToken::Numeric(n) => lookup_by_rowid(conn, &schema, n),
        IdToken::Header(header) => lookup_by_header(conn, &schema, header),
    }
}

fn lookup_by_rowid(conn: &Connection, schema: &Schema, rowid: i64) -> Result<Option<Message>> {
    let sql = format!(
        "{select}
         WHERE m.ROWID = ?
         LIMIT 1",
        select = schema.message_select()?,
    );
    let mut stmt = conn.prepare(&sql)?;
    stmt.query_row(rusqlite::params![rowid], message_from_row)
        .optional()
        .context("failed to look up message")
}

fn lookup_by_header(conn: &Connection, schema: &Schema, header: &str) -> Result<Option<Message>> {
    if schema.global_data_join().is_empty() {
        bail!("this Envelope Index has no RFC Message-ID column to look up {header}");
    }
    let variants = header_variants(header);
    let placeholders = variants
        .iter()
        .map(|_| "g.message_id_header = ?")
        .collect::<Vec<_>>()
        .join(" OR ");
    let sql = format!(
        "{select}
         WHERE {placeholders}
         ORDER BY m.ROWID",
        select = schema.message_select()?,
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(variants.iter()), message_from_row)?;
    let matches = rows.collect::<Result<Vec<_>, _>>()?;
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(matches.into_iter().next().unwrap())),
        _ => {
            let listing = matches
                .iter()
                .map(|m| {
                    format!(
                        "ROWID {} ({}) in {}",
                        m.id,
                        m.subject,
                        m.mailbox.as_deref().unwrap_or("unknown mailbox")
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            bail!(
                "RFC Message-ID {header} matches {} messages: {listing}",
                matches.len()
            );
        }
    }
}

pub fn messages_for_write(
    conn: &Connection,
    id: Option<&str>,
    sender: Option<&str>,
    from_exact: Option<&str>,
    domain: Option<&str>,
    mailbox: Option<&str>,
    max: usize,
) -> Result<Vec<Message>> {
    if id.is_none() && sender.is_none() && from_exact.is_none() && domain.is_none() {
        bail!("provide --id, --sender, --from-exact, or --domain");
    }
    if let Some(id) = id {
        if sender.is_some() || from_exact.is_some() || domain.is_some() {
            bail!("--id cannot be combined with --sender, --from-exact, or --domain");
        }
        let Some(message) = lookup_message(conn, id)? else {
            return Ok(Vec::new());
        };
        if let Some(filter) = mailbox {
            if !mailbox_path_matches(message.mailbox_path.as_deref(), filter) {
                return Ok(Vec::new());
            }
        }
        return Ok(vec![message]);
    }
    let messages = list_messages(
        conn,
        &ListOptions {
            unread: false,
            mailbox: mailbox.map(ToOwned::to_owned),
            sender: sender.map(ToOwned::to_owned),
            from_exact: from_exact.map(ToOwned::to_owned),
            domain: domain.map(ToOwned::to_owned),
            subject: None,
            limit: max.saturating_add(1),
            include_deleted: false,
        },
    )?;
    if messages.len() > max {
        bail!("matched more than --max {max} messages; tighten filters or raise --max");
    }
    Ok(messages)
}

pub fn resolve_move_destination(
    conn: &Connection,
    sources: &[Message],
    to: &str,
) -> Result<Vec<ResolvedDestination>> {
    let wanted = to.trim().trim_matches('/');
    if wanted.is_empty() {
        bail!("--to is required for move");
    }
    let boxes = list_mailboxes(conn)?;
    let mut resolved = Vec::new();
    let mut accounts: Vec<String> = sources.iter().filter_map(|m| m.account.clone()).collect();
    accounts.sort();
    accounts.dedup();
    if accounts.is_empty() {
        bail!("cannot resolve --to {wanted}: source messages have no account");
    }
    for account in accounts {
        let matches: Vec<&Mailbox> = boxes
            .iter()
            .filter(|mb| mb.account.as_deref() == Some(account.as_str()))
            .filter(|mb| mailbox_matches_destination(mb.name.as_deref(), wanted))
            .collect();
        let unique = unique_destination(&matches, wanted, &account)?;
        resolved.push(ResolvedDestination {
            account: account.clone(),
            path: unique
                .name
                .clone()
                .ok_or_else(|| anyhow::anyhow!("mailbox {} has no path", unique.url))?,
            url: unique.url.clone(),
        });
    }
    Ok(resolved)
}

fn mailbox_matches_destination(path: Option<&str>, wanted: &str) -> bool {
    let Some(path) = path else {
        return false;
    };
    path.eq_ignore_ascii_case(wanted)
        || path
            .rsplit('/')
            .next()
            .is_some_and(|last| last.eq_ignore_ascii_case(wanted))
}

fn unique_destination<'a>(
    matches: &[&'a Mailbox],
    wanted: &str,
    account: &str,
) -> Result<&'a Mailbox> {
    let exact: Vec<&&Mailbox> = matches
        .iter()
        .filter(|mb| {
            mb.name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
        })
        .collect();
    match exact.len() {
        1 => return Ok(*exact[0]),
        n if n > 1 => {
            bail!(
                "--to {wanted} is ambiguous in account {account}: {}",
                names_of(matches)
            )
        }
        _ => {}
    }
    match matches.len() {
        1 => Ok(matches[0]),
        0 => bail!("no mailbox named {wanted} in account {account}"),
        _ => bail!(
            "--to {wanted} is ambiguous in account {account}: {}",
            names_of(matches)
        ),
    }
}

fn names_of(matches: &[&Mailbox]) -> String {
    matches
        .iter()
        .filter_map(|mb| mb.name.as_deref())
        .collect::<Vec<_>>()
        .join(", ")
}

fn message_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    let date: Option<i64> = row.get(4)?;
    let mailbox: Option<String> = empty_to_none(row.get::<_, Option<String>>(5)?);
    let parsed = mailbox
        .as_deref()
        .map(parse_mailbox_url)
        .unwrap_or(MailboxRef {
            url: String::new(),
            account: None,
            path: None,
        });
    Ok(Message {
        id: row.get(0)?,
        subject: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        sender_name: empty_to_none(row.get::<_, Option<String>>(2)?),
        sender_address: empty_to_none(row.get::<_, Option<String>>(3)?),
        date: format_timestamp(date),
        mailbox,
        account: parsed.account,
        mailbox_path: parsed.path,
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
    conn: &Connection,
    schema: &Schema,
    opts: &ListOptions,
) -> Result<(String, Vec<Box<dyn rusqlite::ToSql>>)> {
    let mut clauses = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

    if !opts.include_deleted {
        clauses.push(format!("({}) = 0", schema.deleted_expr()?));
    }
    if opts.unread {
        clauses.push(format!("({}) = 0", schema.read_expr()?));
    }
    if let Some(mailbox) = &opts.mailbox {
        if !schema.has_table("mailboxes") || !schema.has_column("messages", "mailbox") {
            bail!("--mailbox requires a mailboxes table and messages.mailbox");
        }
        let ids = matching_mailbox_ids(conn, mailbox)?;
        if ids.is_empty() {
            clauses.push("0 = 1".to_string());
        } else {
            let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
            clauses.push(format!("m.mailbox IN ({placeholders})"));
            for id in ids {
                params.push(Box::new(id));
            }
        }
    }
    let needs_sender = opts.sender.is_some() || opts.from_exact.is_some() || opts.domain.is_some();
    if needs_sender && (!schema.has_table("addresses") || !schema.has_column("messages", "sender"))
    {
        bail!(
            "--sender, --from-exact, and --domain require an addresses table and messages.sender"
        );
    }
    if let Some(sender) = &opts.sender {
        if sender.trim().is_empty() {
            bail!("--sender must not be empty");
        }
        clauses.push("(a.address LIKE ? ESCAPE '\\' OR a.comment LIKE ? ESCAPE '\\')".to_string());
        let pattern = like_contains(sender);
        params.push(Box::new(pattern.clone()));
        params.push(Box::new(pattern));
    }
    if let Some(from_exact) = &opts.from_exact {
        if from_exact.trim().is_empty() {
            bail!("--from-exact must not be empty");
        }
        clauses.push("LOWER(a.address) = LOWER(?)".to_string());
        params.push(Box::new(from_exact.trim().to_string()));
    }
    if let Some(domain) = &opts.domain {
        let domain = domain.trim().trim_start_matches('@').to_string();
        if domain.is_empty() || domain.contains('@') {
            bail!("--domain should be a domain name such as example.com");
        }
        clauses.push("LOWER(SUBSTR(a.address, INSTR(a.address, '@') + 1)) = LOWER(?)".to_string());
        params.push(Box::new(domain));
    }
    if let Some(subject) = &opts.subject {
        if !schema.has_column("messages", "subject") && !schema.has_table("subjects") {
            bail!("--subject requires a subject column or subjects table");
        }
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

fn matching_mailbox_ids(conn: &Connection, filter: &str) -> Result<Vec<i64>> {
    list_mailboxes(conn)?
        .into_iter()
        .filter(|mb| mailbox_path_matches(mb.name.as_deref(), filter))
        .map(|mb| Ok(mb.id))
        .collect()
}

pub fn skip_reason(action: &str, message: &Message) -> Option<&'static str> {
    let kind = mailbox_kind(message.mailbox_path.as_deref());
    match (action, kind) {
        ("trash", MailboxKind::Trash) => Some("already in Trash"),
        ("junk", MailboxKind::Junk) => Some("already in Junk"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_destination_prefers_exact_path() {
        assert!(mailbox_matches_destination(Some("Archive"), "Archive"));
        assert!(mailbox_matches_destination(
            Some("INBOX/Archive"),
            "Archive"
        ));
        assert!(!mailbox_matches_destination(
            Some("INBOX"),
            "INBOX/Receipts"
        ));
    }
}
