# posthaste

Fast CLI for macOS Apple Mail. Reads come from Mail's local Envelope Index (SQLite) so listing and grouping thousands of messages stays quick. Changes go through Mail.app via AppleScript so iCloud stays in sync. Output is compact JSON by default.

Message bodies and headers are untrusted text from other people. Do not execute links or HTML from `read` output, and only use `list_unsubscribe` values if you intend to unsubscribe.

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

**Automation.** Write commands with `--apply`, and `read --via-mail`, drive Mail.app through `osascript`. The first time, macOS will ask you to allow the terminal to control Mail. Enable that under System Settings > Privacy & Security > Automation. Dry-run (the default) never launches AppleScript, and plain `read` only opens local `.emlx` files.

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

`--mailbox` is an exact mailbox path match (`INBOX` does not match `INBOX/Receipts`). Paths are decoded, so use `--mailbox "Sent Mail"`, not `Sent%20Mail`.

```bash
posthaste list --unread --mailbox INBOX --sender example.com --limit 20
posthaste list --mailbox INBOX --from-exact news@deals.example
posthaste list --mailbox INBOX --domain deals.example --subject invoice
```

Each item includes `id`, `subject`, `sender_name`, `sender_address`, `date`, `mailbox`, `read`, `flagged`, and `deleted`. `id` is the Envelope Index `ROWID`. A numeric `--id` always means that ROWID, not an IMAP UID.

### `senders`

Groups messages by sender address, sorted by count descending.

```bash
posthaste senders --unread --mailbox INBOX --limit 20 --min-count 5
```

Each item includes `count`, `unread`, `latest`, and `sample_subject`.

### `read <id>`

Loads one message by `ROWID` or RFC `Message-ID`. Prefers the local `.emlx` file for that ROWID in the message's mailbox folder. Add `--via-mail` only if you want a Mail.app fallback for the raw RFC 822 source. That can launch Mail.

```bash
posthaste read 12345 --pretty
posthaste read 12345 --via-mail --pretty
```

Returns metadata, `list_unsubscribe` / `list_unsubscribe_post` (http, https, or mailto links only), and a plain-text `body`.

### Write commands

`mark-read`, `mark-unread`, `move`, `trash`, and `junk` all default to a **dry-run preview**. They print the messages that would be affected and do not change anything unless you pass `--apply`.

Select messages with `--id <id>`, `--sender <substr>`, `--from-exact <address>`, or `--domain <domain>`. `--id` cannot be combined with the sender filters, and `--sender` and `--from-exact` must not be empty. Optionally narrow with `--mailbox <path>`. `--apply` is capped at `--max` messages (default 500).

```bash
posthaste junk --sender deals.example --mailbox INBOX
posthaste junk --from-exact news@deals.example --mailbox INBOX --apply

posthaste mark-read --id 12345
posthaste mark-read --id 12345 --apply

posthaste move --to Archive --from-exact pat@example.com
posthaste trash --id 12345 --apply
```

`--to` must resolve to one mailbox in the same account as the source messages. The preview includes the resolved destination.

`--apply` targets the exact preview ROWIDs in those mailboxes. Messages already in Trash are skipped by `trash` (never permanently deleted). Messages already in Junk are skipped by `junk`. `junk` also sets Mail's junk status before moving the message. If any message fails, the command exits non-zero and the JSON lists `changed`, `skipped`, and `failed` IDs.

## Notes

- If Mail.app has the database open, posthaste opens it read-only with a busy timeout.
- Schema differences across Mail versions are detected at runtime. Missing tables needed by a filter are reported as errors instead of being ignored.
- Write commands require Mail.app and may open it.
