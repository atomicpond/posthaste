# posthaste

Fast CLI for macOS Apple Mail. Reads come from Mail's local Envelope Index (SQLite) so listing and grouping thousands of messages stays quick. Changes go through Mail.app via AppleScript so iCloud stays in sync. Output is compact JSON by default.

## Install

Requires Rust (Rustup or Homebrew `rust`) on macOS.

```bash
git clone https://github.com/atomicpond/posthaste.git
cd posthaste
cargo build --release
install -m 755 target/release/posthaste /usr/local/bin/posthaste
```

Or run it in place:

```bash
cargo run --release -- mailboxes --pretty
```

## Permissions

**Full Disk Access.** `~/Library/Mail` is protected by macOS. Grant Full Disk Access to the terminal (or other app) that runs `posthaste` in System Settings > Privacy & Security > Full Disk Access. Without it, the Envelope Index and `.emlx` files cannot be read.

**Automation.** Write commands with `--apply` drive Mail.app through `osascript`. The first time, macOS will ask you to allow the terminal to control Mail. Enable that under System Settings > Privacy & Security > Automation. Dry-run (the default) never launches AppleScript.

## Commands

Global flags:

- `--db <path>` — use a specific Envelope Index instead of the latest `~/Library/Mail/V*/MailData/Envelope Index`
- `--pretty` — pretty-print JSON

### `mailboxes`

Lists accounts and mailboxes with total and unread counts.

```bash
posthaste mailboxes --pretty
```

### `list`

Lists messages. Default limit is 50. Deleted messages are omitted.

```bash
posthaste list --unread --mailbox INBOX --sender example.com --subject invoice --limit 20
```

Each item includes `id`, `subject`, `sender_name`, `sender_address`, `date`, `mailbox`, `read`, `flagged`, and `deleted`. `id` is the Envelope Index `ROWID`.

### `senders`

Groups messages by sender address, sorted by count descending.

```bash
posthaste senders --unread --mailbox INBOX --limit 20 --min-count 5
```

Each item includes `count`, `unread`, `latest`, and `sample_subject`.

### `read <id>`

Loads one message by `ROWID`, `remote_id`, `message_id`, or RFC `Message-ID`. Prefers the local `.emlx` file; if that is missing it can fall back to Mail.app for the source. Returns metadata, `list_unsubscribe`, `list_unsubscribe_post`, and a plain-text `body`.

```bash
posthaste read 12345 --pretty
```

### Write commands

`mark-read`, `mark-unread`, `move`, `trash`, and `junk` all default to a **dry-run preview**. They print the messages that would be affected and do not change anything unless you pass `--apply`.

Select messages with `--id <id>` or `--sender <substr>`. Optionally narrow with `--mailbox <substr>`.

```bash
posthaste junk --sender deals.example --mailbox INBOX
posthaste junk --sender deals.example --mailbox INBOX --apply

posthaste mark-read --id 12345
posthaste mark-read --id 12345 --apply

posthaste move --to Archive --sender pat@example.com
posthaste trash --id 12345 --apply
```

`--apply` locates messages in Mail.app by RFC Message-ID (or by sender) and passes those values as `osascript` arguments. Message text is never interpolated into the AppleScript source.

## Notes

- If Mail.app has the database open, posthaste opens it read-only and falls back to `immutable=1` / `nolock=1` when needed.
- Schema differences across Mail V9–V11 are detected at runtime (flag columns vs a flags bitmask, optional `message_global_data`, and so on).
- Write commands require Mail.app and may open it.
