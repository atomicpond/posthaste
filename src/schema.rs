use std::collections::{HashMap, HashSet};

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};

const INSPECTED_TABLES: &[&str] = &[
    "messages",
    "subjects",
    "addresses",
    "mailboxes",
    "message_global_data",
];

#[derive(Debug, Clone)]
pub struct Schema {
    pub tables: HashSet<String>,
    pub columns: HashMap<String, HashSet<String>>,
}

impl Schema {
    pub fn inspect(conn: &Connection) -> Result<Self> {
        let mut tables = HashSet::new();
        let mut stmt = conn.prepare(
            "SELECT name FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%'",
        )?;
        for name in stmt.query_map([], |row| row.get::<_, String>(0))? {
            tables.insert(name?);
        }
        if !tables.contains("messages") {
            bail!("Envelope Index is missing a messages table");
        }

        let mut columns = HashMap::new();
        let mut pragma = conn.prepare("SELECT name FROM pragma_table_info(?1)")?;
        for table in INSPECTED_TABLES {
            if !tables.contains(*table) {
                continue;
            }
            let mut cols = HashSet::new();
            let rows = pragma.query_map(params![table], |row| row.get::<_, String>(0))?;
            for col in rows {
                cols.insert(col?);
            }
            columns.insert((*table).to_string(), cols);
        }

        Ok(Self { tables, columns })
    }

    pub fn has_table(&self, table: &str) -> bool {
        self.tables.contains(table)
    }

    pub fn has_column(&self, table: &str, column: &str) -> bool {
        self.columns
            .get(table)
            .map(|cols| cols.contains(column))
            .unwrap_or(false)
    }

    pub fn require_column(&self, table: &str, column: &str) -> Result<()> {
        if self.has_column(table, column) {
            Ok(())
        } else {
            bail!("Envelope Index is missing {table}.{column}")
        }
    }

    pub fn deleted_expr(&self) -> Result<String> {
        if self.has_column("messages", "deleted") {
            Ok("COALESCE(m.deleted, 0)".to_string())
        } else if self.has_column("messages", "flags") {
            Ok("((COALESCE(m.flags, 0) & 2) != 0)".to_string())
        } else {
            bail!("Envelope Index has no messages.deleted column or flags bitmask")
        }
    }

    pub fn read_expr(&self) -> Result<String> {
        if self.has_column("messages", "read") {
            Ok("COALESCE(m.read, 0)".to_string())
        } else if self.has_column("messages", "flags") {
            Ok("((COALESCE(m.flags, 0) & 1) != 0)".to_string())
        } else {
            bail!("Envelope Index has no messages.read column or flags bitmask")
        }
    }

    pub fn flagged_expr(&self) -> Result<String> {
        if self.has_column("messages", "flagged") {
            Ok("COALESCE(m.flagged, 0)".to_string())
        } else if self.has_column("messages", "flags") {
            Ok("((COALESCE(m.flags, 0) & 16) != 0)".to_string())
        } else {
            bail!("Envelope Index has no messages.flagged column or flags bitmask")
        }
    }

    pub fn date_expr(&self) -> &'static str {
        if self.has_column("messages", "date_received") {
            "m.date_received"
        } else if self.has_column("messages", "date_sent") {
            "m.date_sent"
        } else if self.has_column("messages", "display_date") {
            "m.display_date"
        } else {
            "NULL"
        }
    }

    pub fn subject_select(&self) -> String {
        let prefix = if self.has_column("messages", "subject_prefix") {
            "COALESCE(m.subject_prefix, '')"
        } else {
            "''"
        };
        if self.has_table("subjects") && self.has_column("messages", "subject") {
            format!("({prefix} || COALESCE(s.subject, ''))")
        } else if self.has_column("messages", "subject") {
            format!("({prefix} || COALESCE(CAST(m.subject AS TEXT), ''))")
        } else {
            "''".to_string()
        }
    }

    pub fn subject_join(&self) -> &'static str {
        if self.has_table("subjects") && self.has_column("messages", "subject") {
            "LEFT JOIN subjects s ON m.subject = s.ROWID"
        } else {
            ""
        }
    }

    pub fn sender_join(&self) -> &'static str {
        if self.has_table("addresses") && self.has_column("messages", "sender") {
            "LEFT JOIN addresses a ON m.sender = a.ROWID"
        } else {
            ""
        }
    }

    pub fn mailbox_join(&self) -> &'static str {
        if self.has_table("mailboxes") && self.has_column("messages", "mailbox") {
            "LEFT JOIN mailboxes mb ON m.mailbox = mb.ROWID"
        } else {
            ""
        }
    }

    pub fn global_data_join(&self) -> &'static str {
        if self.has_table("message_global_data")
            && self.has_column("messages", "global_message_id")
            && self.has_column("message_global_data", "message_id_header")
        {
            "LEFT JOIN message_global_data g ON m.global_message_id = g.ROWID"
        } else {
            ""
        }
    }

    pub fn message_id_header_expr(&self) -> &'static str {
        if self.has_table("message_global_data")
            && self.has_column("message_global_data", "message_id_header")
            && !self.global_data_join().is_empty()
        {
            "g.message_id_header"
        } else {
            "NULL"
        }
    }

    pub fn sender_address_expr(&self) -> &'static str {
        if self.has_table("addresses") && self.has_column("messages", "sender") {
            "a.address"
        } else {
            "NULL"
        }
    }

    pub fn sender_name_expr(&self) -> &'static str {
        if self.has_table("addresses")
            && self.has_column("messages", "sender")
            && self.has_column("addresses", "comment")
        {
            "a.comment"
        } else {
            "NULL"
        }
    }

    pub fn mailbox_url_expr(&self) -> &'static str {
        if self.has_table("mailboxes") && self.has_column("mailboxes", "url") {
            "mb.url"
        } else {
            "NULL"
        }
    }

    pub fn remote_id_expr(&self) -> &'static str {
        if self.has_column("messages", "remote_id") {
            "m.remote_id"
        } else {
            "NULL"
        }
    }

    pub fn message_id_expr(&self) -> &'static str {
        if self.has_column("messages", "message_id") {
            "m.message_id"
        } else {
            "NULL"
        }
    }

    pub fn mailbox_total_expr(&self) -> &'static str {
        if self.has_column("mailboxes", "total_count") {
            "COALESCE(mb.total_count, 0)"
        } else {
            "0"
        }
    }

    pub fn mailbox_unread_expr(&self) -> String {
        if self.has_column("mailboxes", "unread_count_adjusted_for_duplicates")
            && self.has_column("mailboxes", "unread_count")
        {
            "COALESCE(mb.unread_count_adjusted_for_duplicates, mb.unread_count, 0)".to_string()
        } else if self.has_column("mailboxes", "unread_count") {
            "COALESCE(mb.unread_count, 0)".to_string()
        } else if self.has_column("mailboxes", "unread_count_adjusted_for_duplicates") {
            "COALESCE(mb.unread_count_adjusted_for_duplicates, 0)".to_string()
        } else {
            "0".to_string()
        }
    }

    pub fn message_select(&self) -> Result<String> {
        let _ = self.deleted_expr()?;
        let _ = self.read_expr()?;
        let _ = self.flagged_expr()?;
        Ok(format!(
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
             {global_join}",
            subject = self.subject_select(),
            sender_name = self.sender_name_expr(),
            sender_address = self.sender_address_expr(),
            date = self.date_expr(),
            mailbox = self.mailbox_url_expr(),
            read = self.read_expr()?,
            flagged = self.flagged_expr()?,
            deleted = self.deleted_expr()?,
            remote_id = self.remote_id_expr(),
            message_id = self.message_id_expr(),
            message_id_header = self.message_id_header_expr(),
            subject_join = self.subject_join(),
            sender_join = self.sender_join(),
            mailbox_join = self.mailbox_join(),
            global_join = self.global_data_join(),
        ))
    }
}

pub fn require_messages(conn: &Connection) -> Result<Schema> {
    Schema::inspect(conn).context("failed to inspect Envelope Index schema")
}

pub fn like_contains(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

pub fn format_timestamp(secs: Option<i64>) -> Option<String> {
    let secs = secs?;
    if secs <= 0 {
        return None;
    }
    let unix = if secs > 100_000_000_000 {
        secs / 1_000
    } else {
        secs
    };
    chrono::DateTime::from_timestamp(unix, 0)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

pub fn parse_id_token(input: &str) -> IdToken<'_> {
    let trimmed = input.trim();
    if let Ok(n) = trimmed.parse::<i64>() {
        IdToken::Numeric(n)
    } else {
        IdToken::Header(trimmed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdToken<'a> {
    Numeric(i64),
    Header(&'a str),
}

pub fn header_variants(header: &str) -> Vec<String> {
    let trimmed = header.trim();
    let bare = trimmed.trim_matches(|c| c == '<' || c == '>');
    let mut variants = vec![trimmed.to_string()];
    if !trimmed.starts_with('<') {
        variants.push(format!("<{bare}>"));
    }
    if trimmed.starts_with('<') && trimmed.ends_with('>') {
        variants.push(bare.to_string());
    }
    variants.sort();
    variants.dedup();
    variants
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_contains_escapes_wildcards() {
        assert_eq!(like_contains("100%_off"), "%100\\%\\_off%");
    }

    #[test]
    fn formats_unix_and_millis() {
        assert_eq!(
            format_timestamp(Some(1_735_689_600)).as_deref(),
            Some("2025-01-01T00:00:00Z")
        );
        assert_eq!(
            format_timestamp(Some(1_735_689_600_000)).as_deref(),
            Some("2025-01-01T00:00:00Z")
        );
        assert_eq!(format_timestamp(Some(0)), None);
    }

    #[test]
    fn header_variants_cover_brackets() {
        let variants = header_variants("<abc@example.com>");
        assert!(variants.contains(&"<abc@example.com>".into()));
        assert!(variants.contains(&"abc@example.com".into()));
    }
}
