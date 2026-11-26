use posthaste::actions::{run_write, ScriptRunner, WriteAction, WriteRequest};
use posthaste::db::{
    list_mailboxes, list_messages, list_senders, lookup_message, ListOptions, SenderOptions,
};
use posthaste::emlx::parse_emlx;
use posthaste::paths::{find_emlx, open_readonly};
use rusqlite::Connection;
use std::fs;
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
          (2, 'imap://am@imap.mail.me.com/Archive', 1, 0);

        INSERT INTO addresses(ROWID, address, comment)
        VALUES
          (1, 'news@deals.example', 'Deals Daily'),
          (2, 'pat@example.com', 'Pat'),
          (3, 'news@deals.example', 'Deals');

        INSERT INTO subjects(ROWID, subject)
        VALUES
          (1, '50% off everything'),
          (2, 'Lunch tomorrow'),
          (3, 'Another deal'),
          (4, 'Old news');

        INSERT INTO message_global_data(ROWID, message_id, message_id_header)
        VALUES
          (10, 1, '<deal-1@deals.example>'),
          (11, 2, '<lunch@example.com>'),
          (12, 3, '<deal-2@deals.example>'),
          (13, 4, '<old@deals.example>');

        INSERT INTO messages(
            ROWID, message_id, global_message_id, remote_id, sender,
            subject_prefix, subject, date_sent, date_received, mailbox,
            flags, read, flagged, deleted
        ) VALUES
          (1, 101, 10, 1001, 1, '', 1, 1735689600, 1735689600, 1, 0, 0, 0, 0),
          (2, 102, 11, 1002, 2, 'Re: ', 2, 1735776000, 1735776000, 1, 1, 1, 0, 0),
          (3, 103, 12, 1003, 3, '', 3, 1735862400, 1735862400, 1, 16, 0, 1, 0),
          (4, 104, 13, 1004, 1, '', 4, 1735516800, 1735516800, 2, 3, 1, 0, 1);
        "#,
    )
    .unwrap();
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

#[test]
fn lists_mailboxes_and_messages() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);

    let boxes = list_mailboxes(&conn).unwrap();
    assert_eq!(boxes.len(), 2);
    let inbox = boxes
        .iter()
        .find(|b| b.name.as_deref() == Some("INBOX"))
        .unwrap();
    assert_eq!(inbox.account.as_deref(), Some("am@imap.mail.me.com"));
    assert_eq!(inbox.total, 3);
    assert_eq!(inbox.unread, 2);

    let all = list_messages(
        &conn,
        &ListOptions {
            limit: 50,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert_eq!(all.len(), 3, "deleted messages are hidden by default");
    assert_eq!(all[0].subject, "Another deal");
    assert!(all[0].flagged);
    assert!(!all[0].read);
    assert_eq!(all[1].subject, "Re: Lunch tomorrow");
    assert!(all[1].read);

    let unread = list_messages(
        &conn,
        &ListOptions {
            unread: true,
            limit: 50,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert_eq!(unread.len(), 2);

    let lunch = list_messages(
        &conn,
        &ListOptions {
            sender: Some("pat@example.com".into()),
            subject: Some("Lunch".into()),
            mailbox: Some("INBOX".into()),
            limit: 10,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert_eq!(lunch.len(), 1);
    assert_eq!(lunch[0].id, 2);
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
            include_deleted: false,
        },
    )
    .unwrap();
    assert_eq!(senders.len(), 2);
    assert_eq!(senders[0].sender_address, "news@deals.example");
    assert_eq!(senders[0].count, 2);
    assert_eq!(senders[0].unread, 2);
    assert_eq!(senders[0].sample_subject.as_deref(), Some("Another deal"));
    assert_eq!(senders[1].sender_address, "pat@example.com");
    assert_eq!(senders[1].count, 1);
    assert_eq!(senders[1].unread, 0);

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
    assert_eq!(limited.len(), 1);
}

#[test]
fn looks_up_by_rowid_remote_id_and_rfc_header() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);

    let by_row = lookup_message(&conn, "1").unwrap().unwrap();
    assert_eq!(by_row.subject, "50% off everything");
    let by_remote = lookup_message(&conn, "1001").unwrap().unwrap();
    assert_eq!(by_remote.id, 1);
    let by_header = lookup_message(&conn, "deal-1@deals.example")
        .unwrap()
        .unwrap();
    assert_eq!(by_header.id, 1);
    assert_eq!(
        by_header.message_id_header.as_deref(),
        Some("<deal-1@deals.example>")
    );
    assert!(lookup_message(&conn, "missing@example.com")
        .unwrap()
        .is_none());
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
fn dry_run_does_not_call_script_runner() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);

    struct PanicRunner;
    impl ScriptRunner for PanicRunner {
        fn run(&self, _script: &str, _args: &[String]) -> anyhow::Result<String> {
            panic!("osascript should not run during dry-run");
        }
    }

    let result = run_write(
        &conn,
        &WriteRequest {
            action: WriteAction::Junk,
            id: None,
            sender: Some("news@deals.example".into()),
            mailbox: Some("INBOX".into()),
            destination: None,
            apply: false,
        },
        &PanicRunner,
    )
    .unwrap();
    assert!(result.dry_run);
    assert!(!result.apply);
    assert_eq!(result.count, 2);
    assert!(result.changed.is_none());
    assert_eq!(result.action, "junk");
}

#[test]
fn apply_uses_static_script_and_argv() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);

    struct CaptureRunner(std::sync::Mutex<(String, Vec<String>)>);
    impl ScriptRunner for CaptureRunner {
        fn run(&self, script: &str, args: &[String]) -> anyhow::Result<String> {
            *self.0.lock().unwrap() = (script.to_string(), args.to_vec());
            Ok("2 2".into())
        }
    }
    let runner = CaptureRunner(std::sync::Mutex::new((String::new(), Vec::new())));
    let result = run_write(
        &conn,
        &WriteRequest {
            action: WriteAction::MarkRead,
            id: None,
            sender: Some("news@deals.example".into()),
            mailbox: Some("INBOX".into()),
            destination: None,
            apply: true,
        },
        &runner,
    )
    .unwrap();
    assert!(!result.dry_run);
    assert_eq!(result.changed, Some(2));
    let (script, args) = runner.0.lock().unwrap().clone();
    assert!(script.contains("on run argv"));
    assert!(!script.contains("news@deals.example"));
    assert_eq!(
        args,
        vec!["mark-read", "sender", "-", "INBOX", "news@deals.example"]
    );
}

#[test]
fn open_readonly_and_emlx_smoke_on_temp_files() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("Envelope Index");
    {
        let conn = Connection::open(&db_path).unwrap();
        modern_schema(&conn);
        seed_modern(&conn);
    }
    let conn = open_readonly(&db_path).unwrap();
    assert_eq!(list_mailboxes(&conn).unwrap().len(), 2);

    let messages = dir
        .path()
        .join("IMAP-am@imap.mail.me.com/INBOX.mbox/Messages");
    fs::create_dir_all(&messages).unwrap();
    let rfc = b"From: a@b.com\r\nSubject: x\r\n\r\nHi";
    let mut bytes = format!("{}\n", rfc.len()).into_bytes();
    bytes.extend_from_slice(rfc);
    let emlx_path = messages.join("1.emlx");
    fs::write(&emlx_path, &bytes).unwrap();
    let found = find_emlx(dir.path(), &[1]).unwrap().unwrap();
    assert_eq!(found, emlx_path);
    assert_eq!(parse_emlx(&bytes).unwrap().body.as_deref(), Some("Hi"));
}

#[test]
fn move_requires_destination() {
    let conn = Connection::open_in_memory().unwrap();
    modern_schema(&conn);
    seed_modern(&conn);
    struct Noop;
    impl ScriptRunner for Noop {
        fn run(&self, _script: &str, _args: &[String]) -> anyhow::Result<String> {
            Ok("0 0".into())
        }
    }
    let err = run_write(
        &conn,
        &WriteRequest {
            action: WriteAction::Move,
            id: Some("1".into()),
            sender: None,
            mailbox: None,
            destination: None,
            apply: true,
        },
        &Noop,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("--to is required"));
}
