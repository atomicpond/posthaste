use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags};
use walkdir::WalkDir;

#[derive(Debug)]
pub enum MailPathError {
    FullDiskAccess { path: PathBuf, source: io::Error },
    NotFound { home: PathBuf },
}

impl std::fmt::Display for MailPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MailPathError::FullDiskAccess { path, .. } => write!(
                f,
                "cannot read {path} (Operation not permitted). Grant Full Disk Access to this terminal or the app running posthaste (System Settings > Privacy & Security > Full Disk Access), then try again.",
                path = path.display()
            ),
            MailPathError::NotFound { home } => write!(
                f,
                "no Envelope Index found under {}/Library/Mail/V*/MailData/",
                home.display()
            ),
        }
    }
}

impl std::error::Error for MailPathError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MailPathError::FullDiskAccess { source, .. } => Some(source),
            MailPathError::NotFound { .. } => None,
        }
    }
}

pub fn mail_root(home: &Path) -> PathBuf {
    home.join("Library").join("Mail")
}

pub fn default_envelope_index() -> Result<PathBuf> {
    let home = home_dir()?;
    find_envelope_index(&home)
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
            bail!(MailPathError::FullDiskAccess {
                path: root,
                source: err,
            });
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            bail!(MailPathError::NotFound {
                home: home.to_path_buf(),
            });
        }
        Err(err) => {
            return Err(err).with_context(|| format!("cannot read {}", root.display()));
        }
    };

    let mut found: Vec<(u32, PathBuf)> = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(version) = parse_mail_version(&name) else {
            continue;
        };
        let path = entry.path().join("MailData").join("Envelope Index");
        match path.try_exists() {
            Ok(true) => found.push((version, path)),
            Ok(false) => {}
            Err(err) if is_permission_denied(&err) => {
                bail!(MailPathError::FullDiskAccess { path, source: err });
            }
            Err(err) => {
                return Err(err).with_context(|| format!("cannot access {}", path.display()));
            }
        }
    }

    found.sort_by_key(|(version, _)| *version);
    found.pop().map(|(_, path)| path).ok_or_else(|| {
        MailPathError::NotFound {
            home: home.to_path_buf(),
        }
        .into()
    })
}

fn parse_mail_version(name: &std::ffi::OsStr) -> Option<u32> {
    let name = name.to_str()?;
    let rest = name.strip_prefix('V')?;
    rest.parse().ok()
}

pub fn is_permission_denied(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || err.raw_os_error() == Some(1)
        || err.raw_os_error() == Some(13)
}

pub fn envelope_version_root(db_path: &Path) -> Option<PathBuf> {
    let mail_data = db_path.parent()?;
    if mail_data.file_name()?.to_str()? != "MailData" {
        return Some(db_path.parent()?.to_path_buf());
    }
    Some(mail_data.parent()?.to_path_buf())
}

pub fn open_readonly(path: &Path) -> Result<Connection> {
    if let Err(err) = fs::metadata(path) {
        if is_permission_denied(&err) {
            bail!(MailPathError::FullDiskAccess {
                path: path.to_path_buf(),
                source: err,
            });
        }
        return Err(err).with_context(|| format!("cannot access {}", path.display()));
    }

    let attempts = [
        format!("file:{}?mode=ro", path_to_uri(path)),
        format!("file:{}?mode=ro&immutable=1", path_to_uri(path)),
        format!("file:{}?mode=ro&nolock=1", path_to_uri(path)),
    ];
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
    let mut last_err: Option<anyhow::Error> = None;
    for uri in attempts {
        match Connection::open_with_flags(&uri, flags) {
            Ok(conn) => match conn.query_row("SELECT 1", [], |row| row.get::<_, i32>(0)) {
                Ok(_) => {
                    let _ = conn.busy_timeout(std::time::Duration::from_millis(250));
                    return Ok(conn);
                }
                Err(err) => last_err = Some(err.into()),
            },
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

pub fn find_emlx(mail_root: &Path, ids: &[i64]) -> Result<Option<PathBuf>> {
    if ids.is_empty() {
        return Ok(None);
    }
    let names: Vec<String> = ids
        .iter()
        .flat_map(|id| [format!("{id}.emlx"), format!("{id}.partial.emlx")])
        .collect();
    match walk_for_names(mail_root, &names) {
        Ok(found) => Ok(found),
        Err(err) if is_permission_denied(&err) => {
            bail!(MailPathError::FullDiskAccess {
                path: mail_root.to_path_buf(),
                source: err,
            });
        }
        Err(err) => Err(err).with_context(|| format!("cannot search {}", mail_root.display())),
    }
}

fn walk_for_names(root: &Path, names: &[String]) -> io::Result<Option<PathBuf>> {
    if !root.exists() {
        return Ok(None);
    }
    for entry in WalkDir::new(root).into_iter().filter_entry(|e| {
        e.file_name()
            .to_str()
            .map(|name| name != "MailData" && name != "Attachments")
            .unwrap_or(true)
    }) {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            if names.iter().any(|candidate| candidate == name) {
                return Ok(Some(entry.into_path()));
            }
        }
    }
    Ok(None)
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
    fn finds_emlx_by_rowid_or_remote_id() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("V10");
        let messages = root.join("IMAP-user@example.com/INBOX.mbox/Data/Messages");
        fs::create_dir_all(&messages).unwrap();
        let expected = messages.join("42.emlx");
        fs::write(&expected, b"0\n").unwrap();
        fs::create_dir_all(root.join("MailData")).unwrap();
        fs::write(root.join("MailData/Envelope Index"), b"").unwrap();
        let found = find_emlx(&root, &[99, 42]).unwrap().unwrap();
        assert_eq!(found, expected);
    }
}
