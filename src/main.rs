use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use posthaste::actions::{run_write, OsascriptRunner, ScriptRunner, WriteAction, WriteRequest};
use posthaste::emlx::{merge_read, parse_emlx_file, parse_rfc822, ReadMessage};
use posthaste::paths::{default_envelope_index, envelope_version_root, find_emlx, open_readonly};
use posthaste::{
    list_mailboxes, list_messages, list_senders, lookup_message, ListOptions, SenderOptions,
};
use rusqlite::Connection;

#[derive(Parser, Debug)]
#[command(
    name = "posthaste",
    version,
    about = "Fast CLI for macOS Apple Mail with JSON output"
)]
struct Cli {
    /// Path to the Envelope Index database
    #[arg(long, global = true, value_name = "PATH")]
    db: Option<PathBuf>,

    /// Pretty-print JSON output
    #[arg(long, global = true)]
    pretty: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// List mailboxes and their total and unread counts
    Mailboxes,
    /// List messages from the Envelope Index
    List(ListArgs),
    /// Group messages by sender address
    Senders(SenderArgs),
    /// Read one message, including unsubscribe headers and a text body
    Read { id: String },
    /// Mark messages as read (dry-run unless --apply)
    MarkRead(WriteArgs),
    /// Mark messages as unread (dry-run unless --apply)
    MarkUnread(WriteArgs),
    /// Move messages to a mailbox (dry-run unless --apply)
    Move(MoveArgs),
    /// Move messages to Trash (dry-run unless --apply)
    Trash(WriteArgs),
    /// Move messages to Junk (dry-run unless --apply)
    Junk(WriteArgs),
}

#[derive(Args, Debug)]
struct ListArgs {
    /// Only unread messages
    #[arg(long)]
    unread: bool,
    /// Filter by mailbox URL or name substring
    #[arg(long)]
    mailbox: Option<String>,
    /// Filter by sender name or address substring
    #[arg(long)]
    sender: Option<String>,
    /// Filter by subject substring
    #[arg(long)]
    subject: Option<String>,
    /// Maximum number of messages to return [default: 50]
    #[arg(long, default_value_t = 50)]
    limit: usize,
}

#[derive(Args, Debug)]
struct SenderArgs {
    /// Only count unread messages
    #[arg(long)]
    unread: bool,
    /// Filter by mailbox URL or name substring
    #[arg(long)]
    mailbox: Option<String>,
    /// Maximum number of senders to return [default: 50]
    #[arg(long, default_value_t = 50)]
    limit: usize,
    /// Hide senders with fewer than this many messages [default: 1]
    #[arg(long, default_value_t = 1)]
    min_count: i64,
}

#[derive(Args, Debug, Clone)]
struct WriteArgs {
    /// Message ROWID, remote_id, message_id, or RFC Message-ID
    #[arg(long)]
    id: Option<String>,
    /// Match by sender name or address substring
    #[arg(long)]
    sender: Option<String>,
    /// Limit matches to a mailbox URL or name substring
    #[arg(long)]
    mailbox: Option<String>,
    /// Apply the change in Mail.app. Without this flag, prints a dry-run preview.
    #[arg(long)]
    apply: bool,
}

#[derive(Args, Debug, Clone)]
struct MoveArgs {
    /// Destination mailbox name or substring
    #[arg(long = "to", required = true)]
    destination: String,
    #[command(flatten)]
    write: WriteArgs,
}

fn main() {
    if let Err(err) = run() {
        let payload = serde_json::json!({ "error": format!("{err:#}") });
        eprintln!("{payload}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let db_path = match &cli.db {
        Some(path) => path.clone(),
        None => default_envelope_index()?,
    };
    let conn = open_readonly(&db_path)?;

    match cli.command {
        Command::Mailboxes => print_json(&list_mailboxes(&conn)?, cli.pretty)?,
        Command::List(args) => {
            let messages = list_messages(
                &conn,
                &ListOptions {
                    unread: args.unread,
                    mailbox: args.mailbox,
                    sender: args.sender,
                    subject: args.subject,
                    limit: args.limit,
                    include_deleted: false,
                },
            )?;
            print_json(&messages, cli.pretty)?;
        }
        Command::Senders(args) => {
            let senders = list_senders(
                &conn,
                &SenderOptions {
                    unread: args.unread,
                    mailbox: args.mailbox,
                    limit: args.limit,
                    min_count: args.min_count,
                    include_deleted: false,
                },
            )?;
            print_json(&senders, cli.pretty)?;
        }
        Command::Read { id } => {
            let message = read_one(&conn, &db_path, &id)?;
            print_json(&message, cli.pretty)?;
        }
        Command::MarkRead(args) => write_cmd(&conn, WriteAction::MarkRead, args, None, cli.pretty)?,
        Command::MarkUnread(args) => {
            write_cmd(&conn, WriteAction::MarkUnread, args, None, cli.pretty)?
        }
        Command::Move(args) => write_cmd(
            &conn,
            WriteAction::Move,
            args.write,
            Some(args.destination),
            cli.pretty,
        )?,
        Command::Trash(args) => write_cmd(&conn, WriteAction::Trash, args, None, cli.pretty)?,
        Command::Junk(args) => write_cmd(&conn, WriteAction::Junk, args, None, cli.pretty)?,
    }
    Ok(())
}

fn write_cmd(
    conn: &Connection,
    action: WriteAction,
    args: WriteArgs,
    destination: Option<String>,
    pretty: bool,
) -> Result<()> {
    let result = run_write(
        conn,
        &WriteRequest {
            action,
            id: args.id,
            sender: args.sender,
            mailbox: args.mailbox,
            destination,
            apply: args.apply,
        },
        &OsascriptRunner,
    )?;
    print_json(&result, pretty)
}

fn read_one(conn: &Connection, db_path: &Path, id: &str) -> Result<ReadMessage> {
    let message =
        lookup_message(conn, id)?.with_context(|| format!("no message found for {id}"))?;
    let mut ids = vec![message.id];
    if let Some(remote_id) = message.remote_id {
        ids.push(remote_id);
    }
    if let Some(message_id) = message.message_id {
        ids.push(message_id);
    }

    if let Some(root) = envelope_version_root(db_path) {
        if let Some(path) = find_emlx(&root, &ids)? {
            let parsed = parse_emlx_file(&path)?;
            return Ok(merge_read(message, parsed, "emlx", Some(&path)));
        }
    }

    if let Some(header) = message.message_id_header.clone() {
        match read_via_osascript(&header) {
            Ok(source) if !source.trim().is_empty() => {
                let parsed = parse_rfc822(source.as_bytes())?;
                return Ok(merge_read(message, parsed, "osascript", None));
            }
            Ok(_) => {}
            Err(err) => {
                let mut fallback = merge_read(
                    message,
                    posthaste::emlx::ParsedMail {
                        subject: None,
                        sender_name: None,
                        sender_address: None,
                        date: None,
                        message_id_header: None,
                        list_unsubscribe: None,
                        list_unsubscribe_post: None,
                        body: None,
                        body_truncated: false,
                    },
                    "index",
                    None,
                );
                fallback.body = Some(format!("body unavailable: {err:#}"));
                return Ok(fallback);
            }
        }
    }

    Ok(merge_read(
        message,
        posthaste::emlx::ParsedMail {
            subject: None,
            sender_name: None,
            sender_address: None,
            date: None,
            message_id_header: None,
            list_unsubscribe: None,
            list_unsubscribe_post: None,
            body: None,
            body_truncated: false,
        },
        "index",
        None,
    ))
}

const MAIL_READ_SCRIPT: &str = r#"on run argv
  if (count of argv) < 1 then error "missing message id"
  set mid to item 1 of argv
  tell application "Mail"
    repeat with acc in accounts
      set boxes to my allMailboxes(acc)
      repeat with mb in boxes
        try
          set hits to (every message of mb whose message id is mid)
          if (count of hits) > 0 then
            set theMsg to item 1 of hits
            set src to ""
            try
              set src to source of theMsg
            end try
            if src is "" then
              try
                set src to content of theMsg
              end try
            end if
            return src
          end if
        end try
      end repeat
    end repeat
  end tell
  error "message not found"
end run

on flattenMailboxes(boxes)
  tell application "Mail"
    set acc to {}
    repeat with mb in boxes
      set end of acc to mb
      try
        set acc to acc & my flattenMailboxes(mailboxes of mb)
      end try
    end repeat
    return acc
  end tell
end flattenMailboxes

on allMailboxes(acc)
  tell application "Mail"
    set boxes to {}
    try
      set end of boxes to inbox of acc
    end try
    try
      set end of boxes to junk mailbox of acc
    end try
    try
      set end of boxes to drafts mailbox of acc
    end try
    try
      set end of boxes to sent mailbox of acc
    end try
    try
      set end of boxes to trash mailbox of acc
    end try
    try
      set boxes to boxes & my flattenMailboxes(mailboxes of acc)
    end try
    return boxes
  end tell
end allMailboxes
"#;

fn read_via_osascript(message_id_header: &str) -> Result<String> {
    let runner = OsascriptRunner;
    let mut last_err = None;
    for variant in posthaste::schema::header_variants(message_id_header) {
        match runner.run(MAIL_READ_SCRIPT, &[variant]) {
            Ok(src) => return Ok(src),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("message not found in Mail.app")))
}

fn print_json<T: serde::Serialize>(value: &T, pretty: bool) -> Result<()> {
    if pretty {
        serde_json::to_writer_pretty(std::io::stdout(), value)?;
        println!();
    } else {
        serde_json::to_writer(std::io::stdout(), value)?;
        println!();
    }
    Ok(())
}
