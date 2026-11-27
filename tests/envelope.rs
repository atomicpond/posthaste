use std::fs;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Command;

use posthaste::actions::{run_write, ScriptRunner, WriteAction, WriteRequest};
use posthaste::db::{
    list_mailboxes, list_messages, list_senders, lookup_message, resolve_move_destination,
    ListOptions, SenderOptions,
};
use posthaste::emlx::parse_emlx;
use posthaste::paths::{find_emlx, open_readonly};
use rusqlite::Connection;
use tempfile::tempdir;

fn modern_schema(conn: &Connection) {
    conn.execute_batch(
        r#"
        CREATE TABLE messages (
            ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
            message_id INTEGER NOT NULL DEFAULT 0,
            global_message_id INTEGER NOT NULL,
            remote_id INTEGER,
            sender INTEGER,
            subject_prefix TEXT,
            subject INTEGER NOT NULL,
            date_sent INTEGER,
            date_received INTEGER,
            mailbox INTEGER NOT NULL,
            flags INTEGER NOT NULL DEFAULT 0,
            read INTEGER NOT NULL DEFAULT 0,
            flagged INTEGER NOT NULL DEFAULT 0,
            deleted INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE subjects (
            ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
            subject TEXT NOT NULL,
            UNIQUE(subject)
        );
        CREATE TABLE addresses (
            ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
            address TEXT NOT NULL,
            comment TEXT NOT NULL,
            UNIQUE(address, comment)
        );
        CREATE TABLE recipients (
            ROWID INTEGER PRIMARY KEY,
            message INTEGER NOT NULL,
            address INTEGER NOT NULL,
            type INTEGER,
            position INTEGER
        );
        CREATE TABLE mailboxes (
            ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
            url TEXT NOT NULL,
            total_count INTEGER NOT NULL DEFAULT 0,
            unread_count INTEGER NOT NULL DEFAULT 0,
            deleted_count INTEGER NOT NULL DEFAULT 0,
            UNIQUE(url)
        );
        CREATE TABLE message_global_data (
            ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
            message_id INTEGER,
            message_id_header TEXT,
            UNIQUE(message_id)
        );
        "#,
    )
    .unwrap();
}

fn seed_modern(conn: &Connection) {
    conn.execute_batch(
        r#"
        INSERT INTO mailboxes(ROWID, url, total_count, unread_count)
        VALUES
          (1, 'imap://am@imap.mail.me.com/INBOX', 3, 2),
          (2, 'imap://am@imap.mail.me.com/Archive', 1, 0),
          (3, 'imap://am@imap.mail.me.com/INBOX/Receipts', 1, 0),
          (4, 'imap://am@imap.mail.me.com/Sent%20Mail', 1, 0),
          (5, 'imap://am@imap.mail.me.com/caf%C3%A9', 1, 0),
          (6, 'imap://am@imap.mail.me.com/Trash', 1, 0),
          (7, 'imap://am@imap.mail.me.com/Archive/Receipts', 0, 0);

        INSERT INTO addresses(ROWID, address, comment)
        VALUES
          (1, 'news@deals.example', 'Deals Daily'),
          (2, 'pat@example.com', 'Pat'),
          (3, 'news@deals.example', 'Deals'),
          (4, 'alerts@chase.com', 'Chase');

        INSERT INTO subjects(ROWID, subject)
        VALUES
          (1, '50% off everything'),
          (2, 'Lunch tomorrow'),
          (3, 'Another deal'),
          (4, 'Old news'),
          (5, 'Receipt'),
          (6, 'Sent copy'),
          (7, 'Café special'),
          (8, 'Already trashed');

        INSERT INTO message_global_data(ROWID, message_id, message_id_header)
        VALUES
          (10, 1, '<deal-1@deals.example>'),
          (11, 2, '<lunch@example.com>'),
          (12, 3, '<deal-2@deals.example>'),
          (13, 4, '<old@deals.example>'),
          (14, 5, '<receipt@example.com>'),
          (15, 6, '<sent@example.com>'),
          (16, 7, '<cafe@example.com>'),
          (17, 8, '<trash@example.com>'),
          (18, 9, '<shared@example.com>');

        INSERT INTO messages(
            ROWID, message_id, global_message_id, remote_id, sender,
            subject_prefix, subject, date_sent, date_received, mailbox,
            flags, read, flagged, deleted
        ) VALUES
          (1, 101, 10, 1001, 1, '', 1, 1735689600, 1735689600, 1, 0, 0, 0, 0),
          (2, 102, 11, 1002, 2, 'Re: ', 2, 1735776000, 1735776000, 1, 1, 1, 0, 0),
          (3, 103, 12, 1003, 3, '', 3, 1735862400, 1735862400, 1, 16, 0, 1, 0),
          (4, 104, 13, 1001, 1, '', 4, 1735516800, 1735516800, 2, 3, 1, 0, 1),
          (5, 105, 14, 2001, 2, '', 5, 1735948800, 1735948800, 3, 0, 0, 0, 0),
          (6, 106, 15, 2002, 2, '', 6, 1736035200, 1736035200, 4, 1, 1, 0, 0),
          (7, 107, 16, 2003, 1, '', 7, 1736121600, 1736121600, 5, 0, 0, 0, 0),
          (8, 108, 17, 2004, 1, '', 8, 1736208000, 1736208000, 6, 2, 1, 0, 0),
          (9, 109, 18, 1, 4, '', 2, 1736294400, 1736294400, 1, 0, 0, 0, 0);
        "#,
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message_global_data(ROWID, message_id, message_id_header) VALUES (19, 10, '<shared@example.com>')",
        [],
    )
    .ok();
    conn.execute(
        "INSERT INTO messages(ROWID, message_id, global_message_id, remote_id, sender, subject_prefix, subject, date_sent, date_received, mailbox, flags, read, flagged, deleted)
         VALUES (10, 110, 19, 3001, 4, '', 2, 1736380800, 1736380800, 2, 0, 0, 0, 0)",
        [],
    )
    .ok();
}

fn flags_only_schema(conn: &Connection) {
    conn.execute_batch(
        r#"
        CREATE TABLE messages (
            ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
            sender INTEGER,
            subject INTEGER NOT NULL,
            date_received INTEGER,
            mailbox INTEGER NOT NULL,
            flags INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE subjects (
            ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
            subject TEXT NOT NULL
        );
        CREATE TABLE addresses (
            ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
            address TEXT NOT NULL,
            comment TEXT NOT NULL
        );
        CREATE TABLE mailboxes (
            ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
            url TEXT NOT NULL
        );
        "#,
    )
    .unwrap();
    conn.execute_batch(
        r#"
        INSERT INTO mailboxes(ROWID, url) VALUES (1, 'imap://user@example.com/INBOX');
        INSERT INTO addresses(ROWID, address, comment) VALUES (1, 'a@example.com', 'A');
        INSERT INTO subjects(ROWID, subject) VALUES (1, 'Flagged unread');
        INSERT INTO messages(ROWID, sender, subject, date_received, mailbox, flags)
        VALUES (9, 1, 1, 1735689600, 1, 16);
        "#,
    )
    .unwrap();
}

fn write_req(action: WriteAction, apply: bool) -> WriteRequest {
    WriteRequest {
        action,
        id: None,
        sender: None,
        from_exact: None,
        domain: None,
        mailbox: None,
        destination: None,
        apply,
        max: 500,
    }
}

#[test]
fn lists_mailboxes_and_messages() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);

    let boxes = list_mailboxes(&conn).unwrap();
    let inbox = boxes
        .iter()
        .find(|b| b.name.as_deref() == Some("INBOX"))
        .unwrap();
    assert_eq!(inbox.account.as_deref(), Some("am@imap.mail.me.com"));
    assert_eq!(inbox.total, 3);
    assert_eq!(inbox.unread, 2);
    assert!(boxes.iter().any(|b| b.name.as_deref() == Some("Sent Mail")));
    assert!(boxes.iter().any(|b| b.name.as_deref() == Some("café")));

    let all = list_messages(
        &conn,
        &ListOptions {
            limit: 50,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert!(
        all.iter().all(|m| !m.deleted),
        "deleted messages are hidden by default"
    );
    assert!(all
        .iter()
        .any(|m| m.subject == "Another deal" && m.flagged && !m.read));
    assert!(all
        .iter()
        .any(|m| m.subject == "Re: Lunch tomorrow" && m.read));
}

#[test]
fn mailbox_filter_is_exact_and_decodes_urls() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);

    let inbox = list_messages(
        &conn,
        &ListOptions {
            mailbox: Some("INBOX".into()),
            limit: 50,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert!(inbox
        .iter()
        .all(|m| m.mailbox_path.as_deref() == Some("INBOX")));
    assert!(!inbox.iter().any(|m| m.subject == "Receipt"));

    let receipts = list_messages(
        &conn,
        &ListOptions {
            mailbox: Some("INBOX/Receipts".into()),
            limit: 50,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].subject, "Receipt");

    let sent = list_messages(
        &conn,
        &ListOptions {
            mailbox: Some("Sent Mail".into()),
            limit: 10,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].subject, "Sent copy");

    let cafe = list_messages(
        &conn,
        &ListOptions {
            mailbox: Some("café".into()),
            limit: 10,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert_eq!(cafe.len(), 1);
    assert_eq!(cafe[0].subject, "Café special");
}

#[test]
fn groups_senders_by_address() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);

    let senders = list_senders(
        &conn,
        &SenderOptions {
            unread: false,
            mailbox: Some("INBOX".into()),
            limit: 5,
            min_count: 1,
            ..SenderOptions::default()
        },
    )
    .unwrap();
    assert!(senders[0].count >= 2);
    assert_eq!(
        senders
            .iter()
            .find(|s| s.sender_address == "news@deals.example")
            .unwrap()
            .count,
        2
    );

    let limited = list_senders(
        &conn,
        &SenderOptions {
            mailbox: Some("INBOX".into()),
            limit: 5,
            min_count: 2,
            ..SenderOptions::default()
        },
    )
    .unwrap();
    assert!(limited.iter().all(|s| s.count >= 2));
}

#[test]
fn looks_up_rowid_only_and_rejects_uid_collisions() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);

    let by_row = lookup_message(&conn, "1").unwrap().unwrap();
    assert_eq!(by_row.subject, "50% off everything");
    assert_eq!(by_row.remote_id, Some(1001));

    let by_uid_collision = lookup_message(&conn, "1001").unwrap();
    assert!(
        by_uid_collision.is_none(),
        "numeric ids must not fall back to remote_id; 1001 is a remote_id, not a ROWID"
    );

    let remote_id_equals_other_rowid = lookup_message(&conn, "1").unwrap().unwrap();
    assert_eq!(remote_id_equals_other_rowid.id, 1);
    assert_ne!(
        remote_id_equals_other_rowid.sender_address.as_deref(),
        Some("alerts@chase.com")
    );

    let by_header = lookup_message(&conn, "deal-1@deals.example")
        .unwrap()
        .unwrap();
    assert_eq!(by_header.id, 1);

    let err = lookup_message(&conn, "shared@example.com").unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("matches 2 messages"), "{msg}");
    assert!(msg.contains("ROWID 9") && msg.contains("ROWID 10"), "{msg}");
}

#[test]
fn missing_addresses_table_fails_sender_filter() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE messages (
            ROWID INTEGER PRIMARY KEY,
            subject INTEGER NOT NULL,
            date_received INTEGER,
            mailbox INTEGER NOT NULL,
            flags INTEGER NOT NULL DEFAULT 0,
            deleted INTEGER NOT NULL DEFAULT 0,
            read INTEGER NOT NULL DEFAULT 0,
            flagged INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE mailboxes (ROWID INTEGER PRIMARY KEY, url TEXT NOT NULL);
        INSERT INTO mailboxes(ROWID, url) VALUES (1, 'imap://user@example.com/INBOX');
        INSERT INTO messages(ROWID, subject, date_received, mailbox, flags, deleted, read, flagged)
        VALUES (1, 0, 1735689600, 1, 0, 0, 0, 0);
        "#,
    )
    .unwrap();
    let err = list_messages(
        &conn,
        &ListOptions {
            sender: Some("news@deals.example".into()),
            limit: 10,
            ..ListOptions::default()
        },
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("--sender"));
}

#[test]
fn flags_only_schema_decodes_bitmask() {
    let conn = Connection::open_in_memory().unwrap();
    flags_only_schema(&conn);
    let messages = list_messages(
        &conn,
        &ListOptions {
            unread: true,
            limit: 10,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert_eq!(messages.len(), 1);
    assert!(!messages[0].read);
    assert!(messages[0].flagged);
    assert!(!messages[0].deleted);
}

#[test]
fn like_filter_treats_percent_literally() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);
    let hits = list_messages(
        &conn,
        &ListOptions {
            subject: Some("50% off".into()),
            limit: 10,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, 1);
}

#[test]
fn from_exact_and_domain_filters() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);
    let exact = list_messages(
        &conn,
        &ListOptions {
            mailbox: Some("INBOX".into()),
            from_exact: Some("pat@example.com".into()),
            limit: 10,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].id, 2);

    let domain = list_messages(
        &conn,
        &ListOptions {
            mailbox: Some("INBOX".into()),
            domain: Some("deals.example".into()),
            limit: 10,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert_eq!(domain.len(), 2);
    assert!(domain
        .iter()
        .all(|m| m.sender_address.as_deref() == Some("news@deals.example")));
}

#[test]
fn dry_run_skips_trash_and_does_not_call_runner() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);

    struct PanicRunner;
    impl ScriptRunner for PanicRunner {
        fn run(&self, _script: &str, _args: &[String]) -> anyhow::Result<String> {
            panic!("osascript should not run during dry-run");
        }
    }

    let mut req = write_req(WriteAction::Trash, false);
    req.sender = Some("news@deals.example".into());
    let result = run_write(&conn, &req, &PanicRunner).unwrap();
    assert!(result.dry_run);
    assert!(result
        .skipped
        .iter()
        .any(|s| s.id == 8 && s.reason.as_deref() == Some("already in Trash")));
    assert!(!result.matched.iter().any(|m| m.id == 8));
    assert!(!result.matched.iter().any(|m| m.deleted));
}

#[test]
fn apply_targets_exact_rowids_and_reports_partial_failure() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);

    struct CaptureRunner(std::sync::Mutex<(String, Vec<String>)>);
    impl ScriptRunner for CaptureRunner {
        fn run(&self, script: &str, args: &[String]) -> anyhow::Result<String> {
            *self.0.lock().unwrap() = (script.to_string(), args.to_vec());
            let rowid = args.last().cloned().unwrap_or_default();
            Ok(format!("changed {rowid}\nfailed 3 not found in Mail\n"))
        }
    }
    let runner = CaptureRunner(std::sync::Mutex::new((String::new(), Vec::new())));
    let mut req = write_req(WriteAction::MarkRead, true);
    req.from_exact = Some("news@deals.example".into());
    req.mailbox = Some("INBOX".into());
    let result = run_write(&conn, &req, &runner).unwrap();
    assert!(!result.dry_run);
    assert!(result.failed.iter().any(|f| f.id == 3));
    assert!(!result.is_complete_success());
    let (script, args) = runner.0.lock().unwrap().clone();
    assert!(script.contains("on run argv"));
    assert!(!script.contains("news@deals.example"));
    assert!(args.contains(&"1".to_string()) || args.contains(&"3".to_string()));
    assert_eq!(args[0], "mark-read");
    assert_eq!(args[1], "");
    assert_eq!(args[2], "");
    assert!(args.contains(&"INBOX".to_string()));
    assert!(!args.iter().any(|a| a.contains("@deals.example")));
}

#[test]
fn move_resolves_unique_destination_and_rejects_ambiguous() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);
    let sources = list_messages(
        &conn,
        &ListOptions {
            mailbox: Some("INBOX".into()),
            from_exact: Some("pat@example.com".into()),
            limit: 10,
            ..ListOptions::default()
        },
    )
    .unwrap();
    let dest = resolve_move_destination(&conn, &sources, "Archive").unwrap();
    assert_eq!(dest.len(), 1);
    assert_eq!(dest[0].path, "Archive");

    struct Noop;
    impl ScriptRunner for Noop {
        fn run(&self, _script: &str, _args: &[String]) -> anyhow::Result<String> {
            Ok(String::new())
        }
    }
    let mut req = write_req(WriteAction::Move, false);
    req.id = Some("2".into());
    req.destination = Some("Archive".into());
    let result = run_write(&conn, &req, &Noop).unwrap();
    assert_eq!(result.destinations[0].path, "Archive");
    assert!(result.dry_run);

    let err = resolve_move_destination(&conn, &sources, "Receipts").unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("ambiguous"), "{msg}");
}

#[test]
fn move_requires_destination() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);
    struct Noop;
    impl ScriptRunner for Noop {
        fn run(&self, _script: &str, _args: &[String]) -> anyhow::Result<String> {
            Ok(String::new())
        }
    }
    let mut req = write_req(WriteAction::Move, true);
    req.id = Some("1".into());
    let err = run_write(&conn, &req, &Noop).unwrap_err();
    assert!(format!("{err:#}").contains("--to is required"));
}

#[test]
fn open_readonly_reads_during_wal_writer() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("Envelope Index");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        modern_schema(&conn);
        seed_modern(&conn);
    }
    let writer = Connection::open(&db_path).unwrap();
    writer
        .execute_batch("BEGIN IMMEDIATE; INSERT INTO subjects(subject) VALUES ('locked');")
        .unwrap();
    let reader = open_readonly(&db_path).unwrap();
    assert!(list_mailboxes(&reader).unwrap().len() >= 6);
    writer.execute_batch("COMMIT;").unwrap();
}

#[test]
fn finds_emlx_and_parses_body() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("V10");
    let messages = root.join("IMAP-am@imap.mail.me.com/INBOX.mbox/Messages");
    fs::create_dir_all(&messages).unwrap();
    let rfc = b"From: a@b.com\r\nSubject: x\r\n\r\nHi";
    let mut bytes = format!("{}\n", rfc.len()).into_bytes();
    bytes.extend_from_slice(rfc);
    let emlx_path = messages.join("1.emlx");
    fs::write(&emlx_path, &bytes).unwrap();
    let found = find_emlx(&root, 1, "imap://am@imap.mail.me.com/INBOX")
        .unwrap()
        .unwrap();
    assert_eq!(found, emlx_path);
    assert_eq!(parse_emlx(&bytes).unwrap().body.as_deref(), Some("Hi"));
}

#[test]
fn apply_respects_max() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);
    struct Noop;
    impl ScriptRunner for Noop {
        fn run(&self, _script: &str, _args: &[String]) -> anyhow::Result<String> {
            panic!("should not apply");
        }
    }
    let mut req = write_req(WriteAction::MarkRead, true);
    req.mailbox = Some("INBOX".into());
    req.sender = Some("@".into());
    req.max = 1;
    let err = run_write(&conn, &req, &Noop).unwrap_err();
    assert!(format!("{err:#}").contains("--max"));
}

#[cfg(target_os = "macos")]
#[test]
fn applescript_compiles() {
    use posthaste::actions::{MAIL_ACTION_SCRIPT, MAIL_READ_SCRIPT};
    compile_script(MAIL_ACTION_SCRIPT);
    compile_script(MAIL_READ_SCRIPT);
}

#[cfg(target_os = "macos")]
fn compile_script(script: &str) {
    let dir = tempdir().unwrap();
    let src: PathBuf = dir.path().join("script.applescript");
    let out: PathBuf = dir.path().join("script.scpt");
    fs::write(&src, script).unwrap();
    let status = Command::new("osacompile")
        .arg("-o")
        .arg(&out)
        .arg(&src)
        .status()
        .expect("osacompile should exist on macOS");
    assert!(status.success(), "osacompile failed for AppleScript");
}

struct PanicRunner;
impl ScriptRunner for PanicRunner {
    fn run(&self, _script: &str, _args: &[String]) -> anyhow::Result<String> {
        panic!("osascript should not run");
    }
}

fn seeded() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);
    conn
}

#[test]
fn empty_sender_filters_are_rejected() {
    let conn = seeded();
    for value in ["", "   "] {
        let mut req = write_req(WriteAction::Trash, true);
        req.sender = Some(value.into());
        req.mailbox = Some("INBOX".into());
        let err = run_write(&conn, &req, &PanicRunner).unwrap_err();
        assert!(format!("{err:#}").contains("--sender must not be empty"));

        let mut req = write_req(WriteAction::Trash, true);
        req.from_exact = Some(value.into());
        let err = run_write(&conn, &req, &PanicRunner).unwrap_err();
        assert!(format!("{err:#}").contains("--from-exact must not be empty"));

        let err = list_messages(
            &conn,
            &ListOptions {
                sender: Some(value.into()),
                ..ListOptions::default()
            },
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("--sender must not be empty"));
    }
}

#[test]
fn id_cannot_be_combined_with_sender_filters() {
    let conn = seeded();
    let mut req = write_req(WriteAction::Trash, true);
    req.id = Some("2".into());
    req.domain = Some("deals.example".into());
    let err = run_write(&conn, &req, &PanicRunner).unwrap_err();
    assert!(format!("{err:#}").contains("--id cannot be combined"));
}

#[test]
fn move_with_no_matches_returns_empty_result() {
    let conn = seeded();
    for apply in [false, true] {
        let mut req = write_req(WriteAction::Move, apply);
        req.from_exact = Some("nobody@example.com".into());
        req.destination = Some("Archive".into());
        let result = run_write(&conn, &req, &PanicRunner).unwrap();
        assert_eq!(result.count, 0);
        assert!(result.matched.is_empty());
        assert!(result.destinations.is_empty());
        assert!(result.failed.is_empty());
    }
}

#[test]
fn apply_works_without_rfc_message_id() {
    let conn = seeded();
    conn.execute(
        "UPDATE message_global_data SET message_id_header = NULL",
        [],
    )
    .unwrap();
    struct ChangeAll;
    impl ScriptRunner for ChangeAll {
        fn run(&self, _script: &str, args: &[String]) -> anyhow::Result<String> {
            Ok(format!("changed {}\n", args.last().unwrap()))
        }
    }
    let mut req = write_req(WriteAction::MarkRead, true);
    req.id = Some("2".into());
    let result = run_write(&conn, &req, &ChangeAll).unwrap();
    assert_eq!(result.changed, vec![2]);
    assert!(result.failed.is_empty());
    assert!(result.is_complete_success());
}

/// Adds `extra` INBOX messages from bulk@bulk.example so an apply spans several batches.
fn seed_bulk(conn: &Connection, extra: i64) {
    conn.execute(
        "INSERT INTO addresses(ROWID, address, comment) VALUES (50, 'bulk@bulk.example', 'Bulk')",
        [],
    )
    .unwrap();
    for n in 0..extra {
        conn.execute(
            "INSERT INTO messages(ROWID, message_id, global_message_id, remote_id, sender, subject_prefix, subject, date_sent, date_received, mailbox, flags, read, flagged, deleted)
             VALUES (?1, ?1, 0, ?1, 50, '', 1, ?2, ?2, 1, 0, 0, 0, 0)",
            [1000 + n, 1_736_500_000 + n],
        )
        .unwrap();
    }
}

/// Reports every rowid as changed for the first `ok_batches` calls, then errors.
struct FailAfter {
    ok_batches: usize,
    calls: std::sync::Mutex<usize>,
}

impl ScriptRunner for FailAfter {
    fn run(&self, _script: &str, args: &[String]) -> anyhow::Result<String> {
        let mut calls = self.calls.lock().unwrap();
        *calls += 1;
        if *calls > self.ok_batches {
            anyhow::bail!("osascript failed: Mail quit");
        }
        // Layout: action, dest account, dest mailbox, group count, then per group
        // account, mailbox path, message count, rowids.
        assert_eq!(args[3], "1");
        let count: usize = args[6].parse().unwrap();
        assert_eq!(args.len(), 7 + count);
        Ok(args[7..]
            .iter()
            .map(|id| format!("changed {id}\n"))
            .collect())
    }
}

#[test]
fn later_batch_failure_keeps_earlier_results() {
    let conn = seeded();
    seed_bulk(&conn, 250);
    let runner = FailAfter {
        ok_batches: 1,
        calls: std::sync::Mutex::new(0),
    };
    let mut req = write_req(WriteAction::Trash, true);
    req.from_exact = Some("bulk@bulk.example".into());
    let result = run_write(&conn, &req, &runner).unwrap();

    assert_eq!(
        *runner.calls.lock().unwrap(),
        2,
        "must stop after the failed batch"
    );
    assert_eq!(result.count, 250);
    assert_eq!(result.changed.len(), 100);
    assert_eq!(result.failed.len(), 150);
    assert!(!result.is_complete_success());
    let unknown = result
        .failed
        .iter()
        .filter(|f| f.reason.as_deref().is_some_and(|r| r.contains("Mail quit")))
        .count();
    let not_attempted = result
        .failed
        .iter()
        .filter(|f| {
            f.reason
                .as_deref()
                .is_some_and(|r| r.starts_with("not attempted"))
        })
        .count();
    assert_eq!((unknown, not_attempted), (100, 50));
    assert!(result
        .changed
        .iter()
        .all(|id| !result.failed.iter().any(|f| f.id == *id)));
}

#[test]
fn first_batch_failure_is_returned_as_an_error() {
    let conn = seeded();
    seed_bulk(&conn, 250);
    let runner = FailAfter {
        ok_batches: 0,
        calls: std::sync::Mutex::new(0),
    };
    let mut req = write_req(WriteAction::Trash, true);
    req.from_exact = Some("bulk@bulk.example".into());
    let err = run_write(&conn, &req, &runner).unwrap_err();
    assert!(format!("{err:#}").contains("Mail quit"));
    assert_eq!(*runner.calls.lock().unwrap(), 1);
}
