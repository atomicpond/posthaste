use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use rusqlite::Connection;
use serde::Serialize;

use crate::db::{
    messages_for_write, resolve_move_destination, skip_reason, Message, ResolvedDestination,
};

pub const APPLY_BATCH_SIZE: usize = 100;
pub const DEFAULT_MAX: usize = 500;

pub const MAIL_ACTION_SCRIPT: &str = r#"on run argv
  with timeout of 3600 seconds
    return my processArgs(argv)
  end timeout
end run

on processArgs(argv)
  if (count of argv) < 4 then error "missing arguments"
  set actionName to item 1 of argv
  set destAccount to item 2 of argv
  set destMailbox to item 3 of argv
  set groupCount to (item 4 of argv) as integer
  set idx to 5
  set outText to ""
  tell application "Mail"
    repeat groupCount times
      set accHint to item idx of argv
      set mbPath to item (idx + 1) of argv
      set msgCount to (item (idx + 2) of argv) as integer
      set idx to idx + 3
      set acc to my findAccount(accHint)
      if acc is missing value then
        repeat msgCount times
          set rowId to item idx of argv
          set idx to idx + 1
          set outText to outText & "failed " & rowId & " account not found" & linefeed
        end repeat
      else
        set mb to my mailboxFromPath(acc, mbPath)
        if mb is missing value then
          repeat msgCount times
            set rowId to item idx of argv
            set idx to idx + 1
            set outText to outText & "failed " & rowId & " mailbox not found" & linefeed
          end repeat
        else
          set destBox to missing value
          if actionName is "move" then
            set destAcc to acc
            if destAccount is not "" then
              set looked to my findAccount(destAccount)
              if looked is not missing value then set destAcc to looked
            end if
            set destBox to my mailboxFromPath(destAcc, destMailbox)
          else if actionName is "trash" then
            set destBox to my childMailboxOf(acc, "Trash")
          else if actionName is "junk" then
            set destBox to my childMailboxOf(acc, "Junk")
          end if
          set needsDest to (actionName is "move" or actionName is "trash" or actionName is "junk")
          repeat msgCount times
            set rowId to item idx of argv
            set idx to idx + 1
            set theMsg to my findMessage(mb, rowId)
            if theMsg is missing value then
              set outText to outText & "failed " & rowId & " not found in Mail" & linefeed
            else if actionName is "trash" and my isTrashMailbox(mb) then
              set outText to outText & "skipped " & rowId & " already in Trash" & linefeed
            else if actionName is "junk" and my isJunkMailbox(mb) then
              set outText to outText & "skipped " & rowId & " already in Junk" & linefeed
            else if needsDest and destBox is missing value then
              set outText to outText & "failed " & rowId & " destination mailbox not found" & linefeed
            else
              try
                if actionName is "mark-read" then
                  set read status of theMsg to true
                else if actionName is "mark-unread" then
                  set read status of theMsg to false
                else if actionName is "trash" then
                  move theMsg to destBox
                else if actionName is "junk" then
                  set junk mail status of theMsg to true
                  move theMsg to destBox
                else if actionName is "move" then
                  move theMsg to destBox
                else
                  error "unknown action"
                end if
                set outText to outText & "changed " & rowId & linefeed
              on error errMsg
                set outText to outText & "failed " & rowId & " " & my oneLine(errMsg) & linefeed
              end try
            end if
          end repeat
        end if
      end if
    end repeat
  end tell
  return outText
end processArgs

on oneLine(msg)
  set t to msg as text
  set AppleScript's text item delimiters to {return, linefeed}
  set parts to text items of t
  set AppleScript's text item delimiters to " "
  set t to parts as text
  set AppleScript's text item delimiters to ""
  return t
end oneLine

on ciEqual(a, b)
  ignoring case
    return a is b
  end ignoring
end ciEqual

on findAccount(hint)
  if hint is "" then return missing value
  tell application "Mail"
    repeat with acc in accounts
      try
        if my ciEqual(id of acc as text, hint) then return acc
      end try
      try
        if my ciEqual(name of acc, hint) then return acc
      end try
      try
        if my ciEqual(user name of acc, hint) then return acc
      end try
      try
        set addrs to email addresses of acc
        repeat with addr in addrs
          if my ciEqual(addr as text, hint) then return acc
        end repeat
      end try
    end repeat
  end tell
  return missing value
end findAccount

on mailboxFromPath(acc, mailboxPath)
  if mailboxPath is "" then return missing value
  set AppleScript's text item delimiters to "/"
  set parts to text items of mailboxPath
  set AppleScript's text item delimiters to ""
  if (count of parts) is 0 then return missing value
  set current to acc
  repeat with partName in parts
    set current to my childMailboxOf(current, partName as text)
    if current is missing value then return missing value
  end repeat
  return current
end mailboxFromPath

on mailboxFallbackNames(wanted)
  if my ciEqual(wanted, "INBOX") or my ciEqual(wanted, "Inbox") then return {"INBOX", "Inbox"}
  if my ciEqual(wanted, "Trash") or my ciEqual(wanted, "Deleted Messages") or my ciEqual(wanted, "Deleted Items") then return {"Trash", "Deleted Messages", "Deleted Items"}
  if my ciEqual(wanted, "Junk") or my ciEqual(wanted, "Spam") then return {"Junk", "Spam"}
  if my ciEqual(wanted, "Sent") or my ciEqual(wanted, "Sent Messages") or my ciEqual(wanted, "Sent Mail") then return {"Sent", "Sent Messages", "Sent Mail"}
  if my ciEqual(wanted, "Drafts") then return {"Drafts"}
  return {}
end mailboxFallbackNames

on childMailboxOf(holder, wanted)
  tell application "Mail"
    try
      set mb to mailbox (wanted) of holder
      set mbName to name of mb
      return mb
    end try
    try
      repeat with mb in mailboxes of holder
        try
          if my ciEqual(name of mb, wanted) then return mb
        end try
      end repeat
    end try
  end tell
  set fallbackNames to my mailboxFallbackNames(wanted)
  repeat with fallbackName in fallbackNames
    tell application "Mail"
      try
        set mb to mailbox (fallbackName as text) of holder
        set mbName to name of mb
        return mb
      end try
    end tell
  end repeat
  return missing value
end childMailboxOf

on findMessage(mb, msgId)
  tell application "Mail"
    try
      return first message of mb whose id is (msgId as integer)
    end try
    try
      return first message of mb whose id is msgId
    end try
  end tell
  return missing value
end findMessage

on isTrashMailbox(mb)
  tell application "Mail"
    try
      set n to name of mb
      if my ciEqual(n, "Trash") or my ciEqual(n, "Deleted Messages") or my ciEqual(n, "Deleted Items") then return true
    end try
  end tell
  return false
end isTrashMailbox

on isJunkMailbox(mb)
  tell application "Mail"
    try
      set n to name of mb
      if my ciEqual(n, "Junk") or my ciEqual(n, "Spam") then return true
    end try
  end tell
  return false
end isJunkMailbox
"#;

pub const MAIL_READ_SCRIPT: &str = r#"on run argv
  with timeout of 3600 seconds
    if (count of argv) < 3 then error "missing arguments"
    set accHint to item 1 of argv
    set mbPath to item 2 of argv
    set rowId to item 3 of argv
    tell application "Mail"
      set acc to my findAccount(accHint)
      if acc is missing value then error "account not found"
      set mb to my mailboxFromPath(acc, mbPath)
      if mb is missing value then error "mailbox not found"
      set theMsg to my findMessage(mb, rowId)
      if theMsg is missing value then error "message not found"
      set src to ""
      try
        set src to source of theMsg
      end try
      if src is "" then error "Mail.app returned no RFC 822 source"
      return src
    end tell
  end timeout
end run

on ciEqual(a, b)
  ignoring case
    return a is b
  end ignoring
end ciEqual

on findAccount(hint)
  if hint is "" then return missing value
  tell application "Mail"
    repeat with acc in accounts
      try
        if my ciEqual(id of acc as text, hint) then return acc
      end try
      try
        if my ciEqual(name of acc, hint) then return acc
      end try
      try
        if my ciEqual(user name of acc, hint) then return acc
      end try
      try
        set addrs to email addresses of acc
        repeat with addr in addrs
          if my ciEqual(addr as text, hint) then return acc
        end repeat
      end try
    end repeat
  end tell
  return missing value
end findAccount

on mailboxFromPath(acc, mailboxPath)
  if mailboxPath is "" then return missing value
  set AppleScript's text item delimiters to "/"
  set parts to text items of mailboxPath
  set AppleScript's text item delimiters to ""
  if (count of parts) is 0 then return missing value
  set current to acc
  repeat with partName in parts
    set current to my childMailboxOf(current, partName as text)
    if current is missing value then return missing value
  end repeat
  return current
end mailboxFromPath

on mailboxFallbackNames(wanted)
  if my ciEqual(wanted, "INBOX") or my ciEqual(wanted, "Inbox") then return {"INBOX", "Inbox"}
  if my ciEqual(wanted, "Trash") or my ciEqual(wanted, "Deleted Messages") or my ciEqual(wanted, "Deleted Items") then return {"Trash", "Deleted Messages", "Deleted Items"}
  if my ciEqual(wanted, "Junk") or my ciEqual(wanted, "Spam") then return {"Junk", "Spam"}
  if my ciEqual(wanted, "Sent") or my ciEqual(wanted, "Sent Messages") or my ciEqual(wanted, "Sent Mail") then return {"Sent", "Sent Messages", "Sent Mail"}
  if my ciEqual(wanted, "Drafts") then return {"Drafts"}
  return {}
end mailboxFallbackNames

on childMailboxOf(holder, wanted)
  tell application "Mail"
    try
      set mb to mailbox (wanted) of holder
      set mbName to name of mb
      return mb
    end try
    try
      repeat with mb in mailboxes of holder
        try
          if my ciEqual(name of mb, wanted) then return mb
        end try
      end repeat
    end try
  end tell
  set fallbackNames to my mailboxFallbackNames(wanted)
  repeat with fallbackName in fallbackNames
    tell application "Mail"
      try
        set mb to mailbox (fallbackName as text) of holder
        set mbName to name of mb
        return mb
      end try
    end tell
  end repeat
  return missing value
end childMailboxOf

on findMessage(mb, msgId)
  tell application "Mail"
    try
      return first message of mb whose id is (msgId as integer)
    end try
    try
      return first message of mb whose id is msgId
    end try
  end tell
  return missing value
end findMessage
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteAction {
    MarkRead,
    MarkUnread,
    Move,
    Trash,
    Junk,
}

impl WriteAction {
    pub fn as_str(self) -> &'static str {
        match self {
            WriteAction::MarkRead => "mark-read",
            WriteAction::MarkUnread => "mark-unread",
            WriteAction::Move => "move",
            WriteAction::Trash => "trash",
            WriteAction::Junk => "junk",
        }
    }
}

#[derive(Debug, Clone)]
pub struct WriteRequest {
    pub action: WriteAction,
    pub id: Option<String>,
    pub sender: Option<String>,
    pub from_exact: Option<String>,
    pub domain: Option<String>,
    pub mailbox: Option<String>,
    pub destination: Option<String>,
    pub apply: bool,
    pub max: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ItemOutcome {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WriteResult {
    pub action: String,
    pub dry_run: bool,
    pub count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<ResolvedDestination>,
    pub changed: Vec<i64>,
    pub skipped: Vec<ItemOutcome>,
    pub failed: Vec<ItemOutcome>,
    pub matched: Vec<Message>,
}

impl WriteResult {
    pub fn expected(&self) -> usize {
        self.matched.len() + self.skipped.len() + self.failed.len()
    }

    pub fn is_complete_success(&self) -> bool {
        self.failed.is_empty() && self.changed.len() + self.skipped.len() == self.count
    }
}

pub trait ScriptRunner {
    fn run(&self, script: &str, args: &[String]) -> Result<String>;
}

pub struct OsascriptRunner;

impl ScriptRunner for OsascriptRunner {
    fn run(&self, script: &str, args: &[String]) -> Result<String> {
        let mut cmd = Command::new("osascript");
        cmd.arg("-")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().context("failed to start osascript")?;
        {
            let mut stdin = child
                .stdin
                .take()
                .context("failed to open osascript stdin")?;
            stdin
                .write_all(script.as_bytes())
                .context("failed to write AppleScript")?;
        }
        let output = child
            .wait_with_output()
            .context("failed to wait for osascript")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            if stderr.contains("not allowed assistive access")
                || stderr.contains("Not authorized")
                || stderr.contains("-1743")
                || stderr.to_lowercase().contains("permission")
            {
                bail!(
                    "Mail automation is not allowed. Grant Automation permission for this terminal or app to control Mail (System Settings > Privacy & Security > Automation), then retry with --apply."
                );
            }
            bail!("osascript failed: {} {}", stderr.trim(), stdout.trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

pub fn run_write<R: ScriptRunner>(
    conn: &Connection,
    request: &WriteRequest,
    runner: &R,
) -> Result<WriteResult> {
    if request.action == WriteAction::Move && request.destination.is_none() {
        bail!("--to is required for move");
    }
    let candidates = messages_for_write(
        conn,
        request.id.as_deref(),
        request.sender.as_deref(),
        request.from_exact.as_deref(),
        request.domain.as_deref(),
        request.mailbox.as_deref(),
        request.max,
    )?;

    let mut skipped = Vec::new();
    let mut matched = Vec::new();
    for message in candidates {
        if let Some(reason) = skip_reason(request.action.as_str(), &message) {
            skipped.push(ItemOutcome {
                id: message.id,
                reason: Some(reason.to_string()),
            });
        } else {
            matched.push(message);
        }
    }

    let destinations = if request.action == WriteAction::Move && !matched.is_empty() {
        if let Some(to) = &request.destination {
            let resolved = resolve_move_destination(conn, &matched, to)?;
            if resolved.is_empty() {
                bail!("no mailbox named {to}");
            }
            if !resolved
                .iter()
                .all(|d| d.path.eq_ignore_ascii_case(&resolved[0].path))
            {
                bail!(
                    "--to {to} resolved to different mailboxes across accounts: {}",
                    resolved
                        .iter()
                        .map(|d| format!("{}:{}", d.account, d.path))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            resolved
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    let destination_path = destinations.first().cloned();

    let count = matched.len() + skipped.len();
    if !request.apply {
        return Ok(WriteResult {
            action: request.action.as_str().to_string(),
            dry_run: true,
            count,
            destinations,
            changed: Vec::new(),
            skipped,
            failed: Vec::new(),
            matched,
        });
    }

    if matched.is_empty() {
        return Ok(WriteResult {
            action: request.action.as_str().to_string(),
            dry_run: false,
            count,
            destinations,
            changed: Vec::new(),
            skipped,
            failed: Vec::new(),
            matched,
        });
    }

    let (prepared, mut failed) = prepare_apply_messages(&matched);
    let mut changed = Vec::new();
    let mut chunks = prepared.chunks(APPLY_BATCH_SIZE);
    let mut first = true;
    while let Some(chunk) = chunks.next() {
        let args = apply_args(
            request.action,
            destination_path.as_ref().map(|d| d.path.as_str()),
            chunk,
        );
        let output = match runner.run(MAIL_ACTION_SCRIPT, &args) {
            Ok(output) => output,
            // First batch: nothing has changed, so return the raw error.
            Err(err) if first => return Err(err),
            // Later batch: keep earlier outcomes; mark this batch unknown and the rest not attempted.
            Err(err) => {
                let reason = format!("batch failed, outcome unknown: {err:#}");
                failed.extend(chunk.iter().map(|item| ItemOutcome {
                    id: item.rowid,
                    reason: Some(reason.clone()),
                }));
                failed.extend(chunks.flatten().map(|item| ItemOutcome {
                    id: item.rowid,
                    reason: Some("not attempted: an earlier batch failed".to_string()),
                }));
                break;
            }
        };
        first = false;
        let parsed = parse_apply_output(&output);
        changed.extend(parsed.changed);
        failed.extend(parsed.failed);
        skipped.extend(parsed.skipped);
        for item in chunk {
            let accounted = changed.contains(&item.rowid)
                || failed.iter().any(|f| f.id == item.rowid)
                || skipped.iter().any(|s| s.id == item.rowid);
            if !accounted {
                failed.push(ItemOutcome {
                    id: item.rowid,
                    reason: Some("no result from Mail.app".to_string()),
                });
            }
        }
    }

    Ok(WriteResult {
        action: request.action.as_str().to_string(),
        dry_run: false,
        count,
        destinations,
        changed,
        skipped,
        failed,
        matched,
    })
}

struct ApplyMessage {
    rowid: i64,
    account: String,
    mailbox_path: String,
}

fn prepare_apply_messages(matched: &[Message]) -> (Vec<ApplyMessage>, Vec<ItemOutcome>) {
    let mut prepared = Vec::with_capacity(matched.len());
    let mut failed = Vec::new();
    for message in matched {
        let Some(account) = message.account.clone() else {
            failed.push(ItemOutcome {
                id: message.id,
                reason: Some("message has no account".to_string()),
            });
            continue;
        };
        let Some(mailbox_path) = message.mailbox_path.clone() else {
            failed.push(ItemOutcome {
                id: message.id,
                reason: Some("message has no mailbox path".to_string()),
            });
            continue;
        };
        prepared.push(ApplyMessage {
            rowid: message.id,
            account,
            mailbox_path,
        });
    }
    (prepared, failed)
}

fn apply_args(
    action: WriteAction,
    destination_path: Option<&str>,
    chunk: &[ApplyMessage],
) -> Vec<String> {
    let mut groups: Vec<(String, String, Vec<&ApplyMessage>)> = Vec::new();
    for item in chunk {
        if let Some(group) = groups
            .iter_mut()
            .find(|(account, path, _)| account == &item.account && path == &item.mailbox_path)
        {
            group.2.push(item);
        } else {
            groups.push((item.account.clone(), item.mailbox_path.clone(), vec![item]));
        }
    }

    let mut args = vec![
        action.as_str().to_string(),
        String::new(),
        destination_path.unwrap_or("").to_string(),
        groups.len().to_string(),
    ];
    for (account, path, items) in groups {
        args.push(account);
        args.push(path);
        args.push(items.len().to_string());
        for item in items {
            args.push(item.rowid.to_string());
        }
    }
    args
}

struct ParsedApply {
    changed: Vec<i64>,
    skipped: Vec<ItemOutcome>,
    failed: Vec<ItemOutcome>,
}

fn parse_apply_output(output: &str) -> ParsedApply {
    let mut parsed = ParsedApply {
        changed: Vec::new(),
        skipped: Vec::new(),
        failed: Vec::new(),
    };
    for line in output.lines() {
        let mut parts = line.splitn(3, ' ');
        let status = parts.next().unwrap_or("");
        let id = parts.next().and_then(|s| s.parse::<i64>().ok());
        let reason = parts
            .next()
            .map(ToOwned::to_owned)
            .filter(|s| !s.is_empty());
        let Some(id) = id else {
            continue;
        };
        match status {
            "changed" => parsed.changed.push(id),
            "skipped" => parsed.skipped.push(ItemOutcome { id, reason }),
            "failed" => parsed.failed.push(ItemOutcome { id, reason }),
            _ => {}
        }
    }
    parsed
}

pub fn read_via_mail<R: ScriptRunner>(
    runner: &R,
    account: &str,
    mailbox_path: &str,
    rowid: i64,
) -> Result<String> {
    let source = runner.run(
        MAIL_READ_SCRIPT,
        &[
            account.to_string(),
            mailbox_path.to_string(),
            rowid.to_string(),
        ],
    )?;
    if source.trim().is_empty() {
        bail!("Mail.app returned no RFC 822 source");
    }
    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_args_group_by_mailbox_and_pass_rowids() {
        let chunk = vec![
            ApplyMessage {
                rowid: 1,
                account: "am@imap.mail.me.com".into(),
                mailbox_path: "INBOX".into(),
            },
            ApplyMessage {
                rowid: 2,
                account: "am@imap.mail.me.com".into(),
                mailbox_path: "INBOX".into(),
            },
        ];
        let args = apply_args(WriteAction::Junk, None, &chunk);
        assert_eq!(
            args,
            vec![
                "junk",
                "",
                "",
                "1",
                "am@imap.mail.me.com",
                "INBOX",
                "2",
                "1",
                "2",
            ]
        );
        assert!(MAIL_ACTION_SCRIPT.contains("on run argv"));
        assert!(MAIL_ACTION_SCRIPT.contains("with timeout of 3600 seconds"));
        assert!(!MAIL_ACTION_SCRIPT.contains("delete theMsg"));
        assert!(MAIL_ACTION_SCRIPT.contains("junk mail status of theMsg to true"));
        // Accounts have no `trash mailbox` / `junk mailbox` property (error -1728).
        assert!(!MAIL_ACTION_SCRIPT.contains("trash mailbox of acc"));
        assert!(!MAIL_ACTION_SCRIPT.contains("junk mailbox of acc"));
        assert!(MAIL_ACTION_SCRIPT.contains("my childMailboxOf(acc, \"Trash\")"));
        assert!(MAIL_ACTION_SCRIPT.contains("my childMailboxOf(acc, \"Junk\")"));
        // The destination check must come before any change to the message.
        let guard = MAIL_ACTION_SCRIPT
            .find("needsDest and destBox is missing value")
            .unwrap();
        let mutate = MAIL_ACTION_SCRIPT
            .find("set junk mail status of theMsg to true")
            .unwrap();
        assert!(guard < mutate);
        assert!(!MAIL_ACTION_SCRIPT.contains("set mid to"));
        assert!(MAIL_ACTION_SCRIPT.contains("id of acc as text"));
        assert!(MAIL_ACTION_SCRIPT.contains("first message of mb whose id is"));
        assert!(!MAIL_ACTION_SCRIPT.contains("whose message id is"));
        assert!(MAIL_ACTION_SCRIPT.contains("mailbox (wanted) of holder"));
        assert!(!MAIL_ACTION_SCRIPT.contains("inbox of acc"));
        assert!(MAIL_READ_SCRIPT.contains("id of acc as text"));
        assert!(MAIL_READ_SCRIPT.contains("first message of mb whose id is"));
        assert!(!MAIL_READ_SCRIPT.contains("whose message id is"));
        assert!(MAIL_READ_SCRIPT.contains("mailbox (wanted) of holder"));
        assert!(!MAIL_READ_SCRIPT.contains("inbox of acc"));
        assert!(!MAIL_ACTION_SCRIPT.contains("news@deals.example"));
    }

    #[test]
    fn parse_counts_and_failures() {
        let parsed = parse_apply_output(
            "changed 1\nskipped 2 already in Trash\nfailed 3 not found in Mail\n",
        );
        assert_eq!(parsed.changed, vec![1]);
        assert_eq!(parsed.skipped[0].id, 2);
        assert_eq!(parsed.failed[0].id, 3);
        assert_eq!(
            parsed.failed[0].reason.as_deref(),
            Some("not found in Mail")
        );
    }
}
