use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use posthaste::actions::{
    read_via_mail, run_write, OsascriptRunner, WriteAction, WriteRequest, DEFAULT_MAX,
};
use posthaste::emlx::{merge_read, parse_emlx_file, parse_rfc822, ParsedMailData, ReadMessage};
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
    Read(ReadArgs),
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
    /// Exact mailbox path, such as INBOX or INBOX/Receipts
    #[arg(long)]
    mailbox: Option<String>,
    /// Filter by sender name or address substring
    #[arg(long)]
    sender: Option<String>,
    /// Match this sender address exactly (case-insensitive)
    #[arg(long)]
    from_exact: Option<String>,
    /// Match senders in this domain (example.com)
    #[arg(long)]
    domain: Option<String>,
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
    /// Exact mailbox path, such as INBOX or INBOX/Receipts
    #[arg(long)]
    mailbox: Option<String>,
    /// Filter by sender name or address substring
    #[arg(long)]
    sender: Option<String>,
    /// Match this sender address exactly (case-insensitive)
    #[arg(long)]
    from_exact: Option<String>,
    /// Match senders in this domain (example.com)
    #[arg(long)]
    domain: Option<String>,
    /// Maximum number of senders to return [default: 50]
    #[arg(long, default_value_t = 50)]
    limit: usize,
    /// Hide senders with fewer than this many messages [default: 1]
    #[arg(long, default_value_t = 1)]
    min_count: i64,
}

#[derive(Args, Debug)]
struct ReadArgs {
    /// Message ROWID or RFC Message-ID
    id: String,
    /// Fall back to Mail.app for the RFC 822 source if the .emlx file is missing
    #[arg(long)]
    via_mail: bool,
}

#[derive(Args, Debug, Clone)]
struct WriteArgs {
    /// Message ROWID or RFC Message-ID
    #[arg(long, conflicts_with_all = ["sender", "from_exact", "domain"])]
    id: Option<String>,
    /// Match by sender name or address substring
    #[arg(long)]
    sender: Option<String>,
    /// Match this sender address exactly (case-insensitive)
    #[arg(long)]
    from_exact: Option<String>,
    /// Match senders in this domain (example.com)
    #[arg(long)]
    domain: Option<String>,
    /// Exact mailbox path, such as INBOX or INBOX/Receipts
    #[arg(long)]
    mailbox: Option<String>,
    /// Maximum messages to change [default: 500]
    #[arg(long, default_value_t = DEFAULT_MAX)]
    max: usize,
    /// Apply the change in Mail.app. Without this flag, prints a dry-run preview.
    #[arg(long)]
    apply: bool,
}

#[derive(Args, Debug, Clone)]
struct MoveArgs {
    /// Destination mailbox path (exact unique match in the same account)
    #[arg(long = "to", required = true)]
    destination: String,
    #[command(flatten)]
    write: WriteArgs,
}

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(err) => {
            let payload = serde_json::json!({ "error": format!("{err:#}") });
            eprintln!("{payload}");
            1
        }
    };
    std::process::exit(code);
}

fn run() -> Result<i32> {
    let cli = Cli::parse();
    let db_path = match &cli.db {
        Some(path) => path.clone(),
        None => default_envelope_index()?,
    };
    let conn = open_readonly(&db_path)?;

    match cli.command {
        Command::Mailboxes => {
            print_json(&list_mailboxes(&conn)?, cli.pretty)?;
            Ok(0)
        }
        Command::List(args) => {
            let messages = list_messages(
                &conn,
                &ListOptions {
                    unread: args.unread,
                    mailbox: args.mailbox,
                    sender: args.sender,
                    from_exact: args.from_exact,
                    domain: args.domain,
                    subject: args.subject,
                    limit: args.limit,
                    include_deleted: false,
                },
            )?;
            print_json(&messages, cli.pretty)?;
            Ok(0)
        }
        Command::Senders(args) => {
            let senders = list_senders(
                &conn,
                &SenderOptions {
                    unread: args.unread,
                    mailbox: args.mailbox,
                    sender: args.sender,
                    from_exact: args.from_exact,
                    domain: args.domain,
                    limit: args.limit,
                    min_count: args.min_count,
                    include_deleted: false,
                },
            )?;
            print_json(&senders, cli.pretty)?;
            Ok(0)
        }
        Command::Read(args) => {
            let message = read_one(&conn, &db_path, &args.id, args.via_mail)?;
            print_json(&message, cli.pretty)?;
            Ok(0)
        }
        Command::MarkRead(args) => write_cmd(&conn, WriteAction::MarkRead, args, None, cli.pretty),
        Command::MarkUnread(args) => {
            write_cmd(&conn, WriteAction::MarkUnread, args, None, cli.pretty)
        }
        Command::Move(args) => write_cmd(
            &conn,
            WriteAction::Move,
            args.write,
            Some(args.destination),
            cli.pretty,
        ),
        Command::Trash(args) => write_cmd(&conn, WriteAction::Trash, args, None, cli.pretty),
        Command::Junk(args) => write_cmd(&conn, WriteAction::Junk, args, None, cli.pretty),
    }
}

fn write_cmd(
    conn: &Connection,
    action: WriteAction,
    args: WriteArgs,
    destination: Option<String>,
    pretty: bool,
) -> Result<i32> {
    let result = run_write(
        conn,
        &WriteRequest {
            action,
            id: args.id,
            sender: args.sender,
            from_exact: args.from_exact,
            domain: args.domain,
            mailbox: args.mailbox,
            destination,
            apply: args.apply,
            max: args.max,
        },
        &OsascriptRunner,
    )?;
    print_json(&result, pretty)?;
    if !result.dry_run && !result.is_complete_success() {
        Ok(1)
    } else {
        Ok(0)
    }
}

fn read_one(conn: &Connection, db_path: &Path, id: &str, via_mail: bool) -> Result<ReadMessage> {
    let message =
        lookup_message(conn, id)?.with_context(|| format!("no message found for {id}"))?;
    if let Some(root) = envelope_version_root(db_path) {
        if let Some(url) = message.mailbox.as_deref() {
            match find_emlx(&root, message.id, url) {
                Ok(Some(path)) => {
                    let parsed = parse_emlx_file(&path)?;
                    return Ok(merge_read(message, parsed, "emlx", Some(&path)));
                }
                Ok(None) => {}
                Err(err) if !via_mail => {
                    return Err(
                        err.context(format!("cannot read the body of message {}", message.id))
                    );
                }
                Err(_) => {}
            }
        }
    }

    if via_mail {
        let account = message
            .account
            .as_deref()
            .context("message has no account for --via-mail")?;
        let mailbox_path = message
            .mailbox_path
            .as_deref()
            .context("message has no mailbox path for --via-mail")?;
        let source = read_via_mail(&OsascriptRunner, account, mailbox_path, message.id)?;
        let parsed = parse_rfc822(source.as_bytes())?;
        return Ok(merge_read(message, parsed, "osascript", None));
    }

    Ok(merge_read(
        message,
        ParsedMailData::default(),
        "index",
        None,
    ))
}

fn print_json<T: serde::Serialize>(value: &T, pretty: bool) -> Result<()> {
    if pretty {
        serde_json::to_writer_pretty(std::io::stdout(), value)?;
    } else {
        serde_json::to_writer(std::io::stdout(), value)?;
    }
    println!();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_conflicts_with_sender_filters() {
        for filter in ["--sender", "--from-exact", "--domain"] {
            let err = Cli::try_parse_from(["posthaste", "trash", "--id", "1", filter, "x.example"])
                .unwrap_err();
            assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
        for cmd in ["mark-read", "mark-unread", "trash", "junk"] {
            assert!(
                Cli::try_parse_from(["posthaste", cmd, "--id", "1", "--mailbox", "INBOX"]).is_ok()
            );
        }
        assert!(Cli::try_parse_from([
            "posthaste",
            "move",
            "--to",
            "Archive",
            "--id",
            "1",
            "--domain",
            "x.example"
        ])
        .is_err());
    }
}
