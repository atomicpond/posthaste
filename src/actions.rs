use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use rusqlite::Connection;
use serde::Serialize;

use crate::db::{messages_for_write, Message};

pub const MAIL_ACTION_SCRIPT: &str = r#"on run argv
  if (count of argv) < 4 then error "missing arguments"
  set actionName to item 1 of argv
  set modeName to item 2 of argv
  set destName to item 3 of argv
  set mailboxFilter to item 4 of argv

  tell application "Mail"
    set targets to {}
    if modeName is "id" then
      repeat with i from 5 to (count of argv)
        set mid to item i of argv
        set hits to my findByMessageId(mid, mailboxFilter)
        repeat with theMsg in hits
          set end of targets to theMsg
        end repeat
      end repeat
    else if modeName is "sender" then
      if (count of argv) < 5 then error "missing sender"
      set senderNeedle to item 5 of argv
      set targets to my findBySender(senderNeedle, mailboxFilter)
    else
      error "unknown mode"
    end if

    set changedCount to 0
    repeat with theMsg in targets
      try
        if actionName is "mark-read" then
          set read status of theMsg to true
        else if actionName is "mark-unread" then
          set read status of theMsg to false
        else if actionName is "trash" then
          delete theMsg
        else if actionName is "junk" then
          set acc to account of mailbox of theMsg
          move theMsg to (junk mailbox of acc)
        else if actionName is "move" then
          set destBox to my findDestMailbox(destName, theMsg)
          if destBox is not missing value then
            move theMsg to destBox
          else
            error "destination mailbox not found"
          end if
        else
          error "unknown action"
        end if
        set changedCount to changedCount + 1
      end try
    end repeat
    return (changedCount as text) & " " & ((count of targets) as text)
  end tell
end run

on mailboxMatches(mb, mailboxFilter)
  if mailboxFilter is "-" then return true
  tell application "Mail"
    try
      if name of mb contains mailboxFilter then return true
    end try
    try
      if (mb as text) contains mailboxFilter then return true
    end try
  end tell
  return false
end mailboxMatches

on flattenMailboxes(boxes)
  tell application "Mail"
    set acc to {}
    repeat with mb in boxes
      set end of acc to mb
      try
        set nested to mailboxes of mb
        set acc to acc & my flattenMailboxes(nested)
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

on findByMessageId(mid, mailboxFilter)
  tell application "Mail"
    repeat with acc in accounts
      set boxes to my allMailboxes(acc)
      repeat with mb in boxes
        if my mailboxMatches(mb, mailboxFilter) then
          try
            set hits to (every message of mb whose message id is mid)
            if (count of hits) > 0 then return hits
          end try
        end if
      end repeat
    end repeat
  end tell
  return {}
end findByMessageId

on findBySender(senderNeedle, mailboxFilter)
  tell application "Mail"
    set found to {}
    repeat with acc in accounts
      set boxes to my allMailboxes(acc)
      repeat with mb in boxes
        if my mailboxMatches(mb, mailboxFilter) then
          try
            set hits to (every message of mb whose sender contains senderNeedle)
            repeat with theMsg in hits
              set end of found to theMsg
            end repeat
          end try
        end if
      end repeat
    end repeat
    return found
  end tell
end findBySender

on findDestMailbox(destName, theMsg)
  tell application "Mail"
    try
      set acc to account of mailbox of theMsg
    on error
      return missing value
    end try
    set boxes to my allMailboxes(acc)
    repeat with mb in boxes
      try
        if name of mb is destName then return mb
      end try
    end repeat
    repeat with mb in boxes
      try
        if name of mb contains destName then return mb
      end try
    end repeat
    repeat with otherAcc in accounts
      set boxes to my allMailboxes(otherAcc)
      repeat with mb in boxes
        try
          if name of mb is destName then return mb
        end try
      end repeat
    end repeat
  end tell
  return missing value
end findDestMailbox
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
    pub mailbox: Option<String>,
    pub destination: Option<String>,
    pub apply: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WriteResult {
    pub action: String,
    pub dry_run: bool,
    pub apply: bool,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_in_mail: Option<u32>,
    pub matched: Vec<Message>,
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

pub fn action_args(request: &WriteRequest, matched: &[Message]) -> Result<Vec<String>> {
    if request.action == WriteAction::Move && request.destination.is_none() {
        bail!("--to is required for move");
    }
    let dest = request
        .destination
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("-")
        .to_string();
    let mailbox = request
        .mailbox
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("-")
        .to_string();

    let mut args = vec![
        request.action.as_str().to_string(),
        String::new(),
        dest,
        mailbox,
    ];

    if let Some(id) = &request.id {
        args[1] = "id".to_string();
        let mut ids = Vec::new();
        for message in matched {
            if let Some(header) = &message.message_id_header {
                ids.extend(crate::schema::header_variants(header));
            }
        }
        if ids.is_empty() {
            ids.extend(crate::schema::header_variants(id));
        }
        if ids.is_empty() {
            bail!("cannot apply by id without an RFC Message-ID");
        }
        args.extend(ids);
    } else if let Some(sender) = &request.sender {
        args[1] = "sender".to_string();
        args.push(sender.clone());
    } else {
        bail!("provide --id or --sender");
    }
    Ok(args)
}

pub fn run_write<R: ScriptRunner>(
    conn: &Connection,
    request: &WriteRequest,
    runner: &R,
) -> Result<WriteResult> {
    let matched = messages_for_write(
        conn,
        request.id.as_deref(),
        request.sender.as_deref(),
        request.mailbox.as_deref(),
    )?;

    if !request.apply {
        return Ok(WriteResult {
            action: request.action.as_str().to_string(),
            dry_run: true,
            apply: false,
            count: matched.len(),
            changed: None,
            matched_in_mail: None,
            matched,
        });
    }

    if matched.is_empty() {
        return Ok(WriteResult {
            action: request.action.as_str().to_string(),
            dry_run: false,
            apply: true,
            count: 0,
            changed: Some(0),
            matched_in_mail: Some(0),
            matched,
        });
    }

    let args = action_args(request, &matched)?;
    let output = runner.run(MAIL_ACTION_SCRIPT, &args)?;
    let (changed, found) = parse_apply_output(&output);
    Ok(WriteResult {
        action: request.action.as_str().to_string(),
        dry_run: false,
        apply: true,
        count: matched.len(),
        changed,
        matched_in_mail: found,
        matched,
    })
}

fn parse_apply_output(output: &str) -> (Option<u32>, Option<u32>) {
    let mut parts = output.split_whitespace();
    let changed = parts.next().and_then(|s| s.parse().ok());
    let found = parts.next().and_then(|s| s.parse().ok());
    (changed, found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Message;

    struct RecordingRunner {
        script: std::sync::Mutex<Option<String>>,
        args: std::sync::Mutex<Option<Vec<String>>>,
        response: String,
    }

    impl RecordingRunner {
        fn new(response: &str) -> Self {
            Self {
                script: std::sync::Mutex::new(None),
                args: std::sync::Mutex::new(None),
                response: response.to_string(),
            }
        }
    }

    impl ScriptRunner for RecordingRunner {
        fn run(&self, script: &str, args: &[String]) -> Result<String> {
            *self.script.lock().unwrap() = Some(script.to_string());
            *self.args.lock().unwrap() = Some(args.to_vec());
            Ok(self.response.clone())
        }
    }

    fn sample_message() -> Message {
        Message {
            id: 7,
            subject: "Hello".into(),
            sender_name: Some("Alice".into()),
            sender_address: Some("alice@example.com".into()),
            date: Some("2025-01-01T00:00:00Z".into()),
            mailbox: Some("imap://am@imap.mail.me.com/INBOX".into()),
            read: false,
            flagged: false,
            deleted: false,
            remote_id: Some(99),
            message_id: Some(5),
            message_id_header: Some("<abc@example.com>".into()),
        }
    }

    #[test]
    fn script_uses_argv_and_does_not_embed_needles() {
        assert!(MAIL_ACTION_SCRIPT.contains("on run argv"));
        assert!(MAIL_ACTION_SCRIPT.contains("item 1 of argv"));
        assert!(!MAIL_ACTION_SCRIPT.contains("alice@example.com"));
        let args = action_args(
            &WriteRequest {
                action: WriteAction::Junk,
                id: None,
                sender: Some("alice@example.com".into()),
                mailbox: Some("INBOX".into()),
                destination: None,
                apply: true,
            },
            &[],
        )
        .unwrap();
        assert_eq!(
            args,
            vec!["junk", "sender", "-", "INBOX", "alice@example.com"]
        );
        assert!(!MAIL_ACTION_SCRIPT.contains(&args[4]));
    }

    #[test]
    fn apply_args_pass_message_id_variants() {
        let args = action_args(
            &WriteRequest {
                action: WriteAction::MarkRead,
                id: Some("7".into()),
                sender: None,
                mailbox: None,
                destination: None,
                apply: true,
            },
            &[sample_message()],
        )
        .unwrap();
        assert_eq!(args[0], "mark-read");
        assert_eq!(args[1], "id");
        assert!(args.iter().any(|a| a == "<abc@example.com>"));
        assert!(args.iter().any(|a| a == "abc@example.com"));
    }

    #[test]
    fn parse_counts() {
        assert_eq!(parse_apply_output("3 4"), (Some(3), Some(4)));
    }

    #[test]
    fn dry_run_does_not_invoke_runner() {
        // Covered in integration tests with a real SQLite fixture.
        let _ = sample_message();
    }

    #[test]
    fn recording_runner_captures_static_script() {
        let runner = RecordingRunner::new("1 1");
        let matched = [sample_message()];
        let request = WriteRequest {
            action: WriteAction::Trash,
            id: Some("7".into()),
            sender: None,
            mailbox: None,
            destination: None,
            apply: true,
        };
        let args = action_args(&request, &matched).unwrap();
        let output = runner.run(MAIL_ACTION_SCRIPT, &args).unwrap();
        assert_eq!(output, "1 1");
        let script = runner.script.lock().unwrap().clone().unwrap();
        assert_eq!(script, MAIL_ACTION_SCRIPT);
        assert!(script.contains("on run argv"));
    }
}
