use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use rusqlite::Connection;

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
        let names = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for name in names {
            tables.insert(name?);
        }

        let mut columns = HashMap::new();
        for table in &tables {
            let mut cols = HashSet::new();
            let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            for col in rows {
                cols.insert(col?);
            }
            columns.insert(table.clone(), cols);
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

    pub fn flag_expr(&self, column: &str, flag_bit: i64) -> String {
        if self.has_column("messages", column) {
            format!("COALESCE(m.{column}, 0)")
        } else if self.has_column("messages", "flags") {
            format!("((COALESCE(m.flags, 0) & {flag_bit}) != 0)")
        } else {
            "0".to_string()
        }
    }

    pub fn read_expr(&self) -> String {
        self.flag_expr("read", 1)
    }

    pub fn flagged_expr(&self) -> String {
        self.flag_expr("flagged", 16)
    }

    pub fn deleted_expr(&self) -> String {
        self.flag_expr("deleted", 2)
    }

    pub fn date_expr(&self) -> &'static str {
        if self.has_column("messages", "date_received") {
            "m.date_received"
        } else if self.has_column("messages", "date_sent") {
            "m.date_sent"
        } else if self.has_column("messages", "display_date") {
            "m.display_date"
        } else {
            "0"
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
            format!("({prefix} || COALESCE(m.subject, ''))")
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
        } else if self.has_table("message_global_data")
            && self.has_column("message_global_data", "message_id_header")
            && self.has_column("message_global_data", "message_id")
        {
            "LEFT JOIN message_global_data g ON g.message_id = m.ROWID"
        } else {
            ""
        }
    }

    pub fn message_id_header_expr(&self) -> &'static str {
        if self.has_table("message_global_data")
            && self.has_column("message_global_data", "message_id_header")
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

    pub fn mailbox_total_expr(&self) -> String {
        if self.has_column("mailboxes", "total_count") {
            "COALESCE(mb.total_count, 0)".to_string()
        } else {
            "0".to_string()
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
    let unix = if secs < 1_000_000_000 {
        secs + 978_307_200
    } else if secs > 100_000_000_000 {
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

pub fn require_messages(conn: &Connection) -> Result<Schema> {
    let schema = Schema::inspect(conn).context("failed to inspect Envelope Index schema")?;
    if !schema.has_table("messages") {
        anyhow::bail!("Envelope Index is missing a messages table");
    }
    Ok(schema)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_contains_escapes_wildcards() {
        assert_eq!(like_contains("100%_off"), "%100\\%\\_off%");
    }

    #[test]
    fn formats_unix_and_apple_epochs() {
        assert_eq!(
            format_timestamp(Some(1_735_689_600)).as_deref(),
            Some("2025-01-01T00:00:00Z")
        );
        let apple = 1_735_689_600 - 978_307_200;
        assert_eq!(
            format_timestamp(Some(apple)).as_deref(),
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
