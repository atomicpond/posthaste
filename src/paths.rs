use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxRef {
    pub url: String,
    pub account: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailboxKind {
    Normal,
    Trash,
    Junk,
}

pub fn mail_root(home: &Path) -> PathBuf {
    home.join("Library").join("Mail")
}

pub fn default_envelope_index() -> Result<PathBuf> {
    find_envelope_index(&home_dir()?)
}

pub fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

pub fn find_envelope_index(home: &Path) -> Result<PathBuf> {
    let root = mail_root(home);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(err) if is_permission_denied(&err) => {
            bail!(
                "cannot read {} (Operation not permitted). Grant Full Disk Access to this terminal or the app running posthaste (System Settings > Privacy & Security > Full Disk Access), then try again.",
                root.display()
            );
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            bail!(
                "no Envelope Index found under {}/Library/Mail/V*/MailData/",
                home.display()
            );
        }
        Err(err) => {
            return Err(err).with_context(|| format!("cannot read {}", root.display()));
        }
    };

    let mut found: Vec<(u32, PathBuf)> = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(version) = parse_mail_version(&entry.file_name()) else {
            continue;
        };
        let path = entry.path().join("MailData").join("Envelope Index");
        match path.try_exists() {
            Ok(true) => found.push((version, path)),
            Ok(false) => {}
            Err(err) if is_permission_denied(&err) => {
                bail!(
                    "cannot read {} (Operation not permitted). Grant Full Disk Access to this terminal or the app running posthaste (System Settings > Privacy & Security > Full Disk Access), then try again.",
                    path.display()
                );
            }
            Err(err) => {
                return Err(err).with_context(|| format!("cannot access {}", path.display()));
            }
        }
    }

    found.sort_by_key(|(version, _)| *version);
    found.pop().map(|(_, path)| path).ok_or_else(|| {
        anyhow::anyhow!(
            "no Envelope Index found under {}/Library/Mail/V*/MailData/",
            home.display()
        )
    })
}

fn parse_mail_version(name: &std::ffi::OsStr) -> Option<u32> {
    name.to_str()?.strip_prefix('V')?.parse().ok()
}

pub fn is_permission_denied(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || err.raw_os_error() == Some(1)
        || err.raw_os_error() == Some(13)
}

pub fn envelope_version_root(db_path: &Path) -> Option<PathBuf> {
    let mail_data = db_path.parent()?;
    if mail_data.file_name()?.to_str()? != "MailData" {
        return Some(mail_data.to_path_buf());
    }
    Some(mail_data.parent()?.to_path_buf())
}

pub fn open_readonly(path: &Path) -> Result<Connection> {
    if let Err(err) = fs::metadata(path) {
        if is_permission_denied(&err) {
            bail!(
                "cannot read {} (Operation not permitted). Grant Full Disk Access to this terminal or the app running posthaste (System Settings > Privacy & Security > Full Disk Access), then try again.",
                path.display()
            );
        }
        return Err(err).with_context(|| format!("cannot access {}", path.display()));
    }

    let attempts = [
        format!("file:{}?mode=ro", path_to_uri(path)),
        format!("file:{}?mode=ro&nolock=1", path_to_uri(path)),
    ];
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
    let mut last_err: Option<anyhow::Error> = None;
    for uri in attempts {
        match Connection::open_with_flags(&uri, flags) {
            Ok(conn) => {
                let _ = conn.busy_timeout(Duration::from_millis(2000));
                match conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
                    row.get::<_, i64>(0)
                }) {
                    Ok(_) => return Ok(conn),
                    Err(err) => last_err = Some(err.into()),
                }
            }
            Err(err) => last_err = Some(err.into()),
        }
    }
    match last_err {
        Some(err) => Err(err).context(format!(
            "could not open Envelope Index at {} in read-only mode",
            path.display()
        )),
        None => bail!("could not open Envelope Index at {}", path.display()),
    }
}

pub fn path_to_uri(path: &Path) -> String {
    let mut out = String::new();
    for raw in path.to_string_lossy().bytes() {
        match raw {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(raw as char);
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{raw:02X}")),
        }
    }
    out
}

pub fn percent_decode(input: &str) -> String {
    let raw = input.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let Ok(value) =
                u8::from_str_radix(std::str::from_utf8(&raw[i + 1..i + 3]).unwrap_or(""), 16)
            {
                bytes.push(value);
                i += 3;
                continue;
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn parse_mailbox_url(url: &str) -> MailboxRef {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return MailboxRef {
            url: String::new(),
            account: None,
            path: None,
        };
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
        Some(percent_decode(account))
    };
    let path = path
        .map(percent_decode)
        .map(|s| s.trim_matches('/').to_string())
        .filter(|s| !s.is_empty());
    MailboxRef {
        url: trimmed.to_string(),
        account,
        path,
    }
}

pub fn mailbox_kind(path: Option<&str>) -> MailboxKind {
    let Some(path) = path else {
        return MailboxKind::Normal;
    };
    let last = path.rsplit('/').next().unwrap_or(path);
    match last.to_ascii_lowercase().as_str() {
        "trash" | "deleted messages" | "deleted items" | "bin" | "recycle bin" => {
            MailboxKind::Trash
        }
        "junk" | "spam" | "junk e-mail" | "junk email" | "bulk mail" => MailboxKind::Junk,
        _ => MailboxKind::Normal,
    }
}

pub fn mailbox_path_matches(path: Option<&str>, filter: &str) -> bool {
    let Some(path) = path else {
        return false;
    };
    path.eq_ignore_ascii_case(filter.trim_matches('/'))
}

pub fn find_emlx(mail_root: &Path, rowid: i64, mailbox_url: &str) -> Result<Option<PathBuf>> {
    let parsed = parse_mailbox_url(mailbox_url);
    let Some(mailbox_path) = parsed.path.as_deref() else {
        return Ok(None);
    };
    let names = [format!("{rowid}.emlx"), format!("{rowid}.partial.emlx")];
    let account_dirs = match account_dirs(mail_root, parsed.account.as_deref()) {
        Ok(dirs) => dirs,
        Err(err) if is_permission_denied(&err) => {
            bail!(
                "cannot read {} (Operation not permitted). Grant Full Disk Access to this terminal or the app running posthaste (System Settings > Privacy & Security > Full Disk Access), then try again.",
                mail_root.display()
            );
        }
        Err(err) => {
            return Err(err).with_context(|| format!("cannot search {}", mail_root.display()));
        }
    };

    for dir in account_dirs {
        if let Some(mbox) = resolve_mbox_dir(&dir, mailbox_path) {
            if let Some(found) = emlx_in_mbox(&mbox, &names) {
                return Ok(Some(found));
            }
        }
    }
    Ok(None)
}

fn account_dirs(mail_root: &Path, account: Option<&str>) -> io::Result<Vec<PathBuf>> {
    if !mail_root.exists() {
        return Ok(Vec::new());
    }
    let mut all = Vec::new();
    collect_account_dirs(mail_root, &mut all)?;
    if let Some(mailboxes) = some_dir(mail_root.join("Mailboxes")) {
        collect_account_dirs(&mailboxes, &mut all)?;
        all.push(mailboxes);
    }

    let hints = account_hints(account);
    if hints.is_empty() {
        return Ok(all);
    }
    let matched: Vec<PathBuf> = all
        .iter()
        .filter(|dir| {
            let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
            hints.iter().any(|hint| {
                name.eq_ignore_ascii_case(hint)
                    || name
                        .to_ascii_lowercase()
                        .contains(&hint.to_ascii_lowercase())
            })
        })
        .cloned()
        .collect();
    if matched.is_empty() {
        Ok(all)
    } else {
        Ok(matched)
    }
}

fn collect_account_dirs(root: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if matches!(
            name.as_ref(),
            "MailData" | "Attachments" | "Bundles" | "Mailboxes" | "V1" | "V2"
        ) {
            continue;
        }
        out.push(entry.path());
    }
    Ok(())
}

fn account_hints(account: Option<&str>) -> Vec<String> {
    let Some(account) = account else {
        return Vec::new();
    };
    let mut hints = vec![account.to_string()];
    if let Some((user, host)) = account.split_once('@') {
        hints.push(user.to_string());
        hints.push(format!("IMAP-{account}"));
        hints.push(format!("iCloud-{account}"));
        hints.push(format!("iCloud-{user}"));
        if host.contains("mail.me.com") || host.contains("icloud.com") {
            hints.push(format!("{user}@icloud.com"));
        }
    }
    hints
}

fn resolve_mbox_dir(account_dir: &Path, mailbox_path: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = mailbox_path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let roots = [account_dir.to_path_buf(), account_dir.join("Mailboxes")];
    for root in roots {
        if !root.is_dir() && root != account_dir {
            continue;
        }
        if let Some(found) = walk_mbox_parts(&root, &parts) {
            return Some(found);
        }
    }
    None
}

fn walk_mbox_parts(root: &Path, parts: &[&str]) -> Option<PathBuf> {
    let mut current = root.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        let candidates = [current.join(format!("{part}.mbox")), current.join(part)];
        let mut next = None;
        for candidate in candidates {
            if candidate.is_dir() {
                next = Some(candidate);
                break;
            }
        }
        if let Some(dir) = next {
            current = dir;
        } else if i == parts.len() - 1 {
            return None;
        } else {
            return None;
        }
    }
    Some(current)
}

fn emlx_in_mbox(mbox: &Path, names: &[String]) -> Option<PathBuf> {
    let dirs = [
        mbox.to_path_buf(),
        mbox.join("Messages"),
        mbox.join("Data").join("Messages"),
    ];
    for dir in dirs {
        for name in names {
            let path = dir.join(name);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    walk_named(mbox, names)
}

fn walk_named(root: &Path, names: &[String]) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if names.iter().any(|candidate| candidate == name) {
                    return Some(path);
                }
            }
        } else if ft.is_dir() {
            if let Some(found) = walk_named(&path, names) {
                return Some(found);
            }
        }
    }
    None
}

fn some_dir(path: PathBuf) -> Option<PathBuf> {
    path.is_dir().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn finds_latest_envelope_index() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        for version in ["V9", "V10", "V11"] {
            let mail_data = home.join("Library/Mail").join(version).join("MailData");
            fs::create_dir_all(&mail_data).unwrap();
            fs::write(mail_data.join("Envelope Index"), b"").unwrap();
        }
        fs::create_dir_all(home.join("Library/Mail/V8/MailData")).unwrap();
        let found = find_envelope_index(home).unwrap();
        assert!(found.ends_with("V11/MailData/Envelope Index"));
    }

    #[test]
    fn missing_mail_dir_is_not_found() {
        let dir = tempdir().unwrap();
        let err = find_envelope_index(dir.path()).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("no Envelope Index found"), "{msg}");
    }

    #[test]
    fn uri_encodes_spaces() {
        let path = Path::new("/Users/am/Library/Mail/V10/MailData/Envelope Index");
        assert_eq!(
            path_to_uri(path),
            "/Users/am/Library/Mail/V10/MailData/Envelope%20Index"
        );
    }

    #[test]
    fn percent_decode_handles_spaces_and_utf8() {
        assert_eq!(percent_decode("Sent%20Mail"), "Sent Mail");
        assert_eq!(percent_decode("caf%C3%A9"), "café");
        assert_eq!(percent_decode("already café"), "already café");
    }

    #[test]
    fn parses_imap_mailbox_urls() {
        let parsed = parse_mailbox_url("imap://am@imap.mail.me.com/INBOX");
        assert_eq!(parsed.account.as_deref(), Some("am@imap.mail.me.com"));
        assert_eq!(parsed.path.as_deref(), Some("INBOX"));

        let parsed = parse_mailbox_url("imap://user@gmail.com/[Gmail]/Sent%20Mail");
        assert_eq!(parsed.account.as_deref(), Some("user@gmail.com"));
        assert_eq!(parsed.path.as_deref(), Some("[Gmail]/Sent Mail"));

        let parsed = parse_mailbox_url("imap://user@example.com/caf%C3%A9");
        assert_eq!(parsed.path.as_deref(), Some("café"));
    }

    #[test]
    fn inbox_filter_is_exact() {
        assert!(mailbox_path_matches(Some("INBOX"), "INBOX"));
        assert!(mailbox_path_matches(Some("INBOX"), "inbox"));
        assert!(!mailbox_path_matches(Some("INBOX/Receipts"), "INBOX"));
        assert!(mailbox_path_matches(
            Some("INBOX/Receipts"),
            "INBOX/Receipts"
        ));
    }

    #[test]
    fn finds_emlx_by_rowid_in_mailbox_mbox() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("V10");
        let messages = root.join("IMAP-user@example.com/INBOX.mbox/Data/Messages");
        fs::create_dir_all(&messages).unwrap();
        let expected = messages.join("42.emlx");
        fs::write(&expected, b"0\n").unwrap();
        let other = root.join("IMAP-other@example.com/INBOX.mbox/Data/Messages");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("42.emlx"), b"wrong\n").unwrap();
        let found = find_emlx(&root, 42, "imap://user@example.com/INBOX")
            .unwrap()
            .unwrap();
        assert_eq!(found, expected);
    }

    #[test]
    fn finds_emlx_in_uuid_data_messages_layout() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("V10");
        let account = "D75484F7-B302-4366-ABA9-C26AB24C0163";
        let messages = root.join(format!(
            "{account}/INBOX.mbox/9B4FE6AF-C29F-49DF-9E8A-D3DC8F55CB1D/Data/4/1/Messages"
        ));
        fs::create_dir_all(&messages).unwrap();
        let expected = messages.join("14803.emlx");
        fs::write(&expected, b"0\n").unwrap();
        let found = find_emlx(&root, 14803, &format!("imap://{account}/INBOX"))
            .unwrap()
            .unwrap();
        assert_eq!(found, expected);
    }

    #[test]
    fn does_not_use_remote_id_filenames() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("V10");
        let messages = root.join("IMAP-user@example.com/INBOX.mbox/Messages");
        fs::create_dir_all(&messages).unwrap();
        fs::write(messages.join("1001.emlx"), b"remote\n").unwrap();
        assert!(find_emlx(&root, 42, "imap://user@example.com/INBOX")
            .unwrap()
            .is_none());
    }
}
