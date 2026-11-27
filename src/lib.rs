pub mod actions;
pub mod db;
pub mod emlx;
pub mod paths;
pub mod schema;

pub use actions::{run_write, ScriptRunner, WriteAction, WriteRequest, WriteResult};
pub use db::{
    list_mailboxes, list_messages, list_senders, lookup_message, ListOptions, Mailbox, Message,
    SenderGroup, SenderOptions,
};
pub use emlx::{parse_emlx, parse_rfc822, ReadMessage};
pub use paths::{default_envelope_index, find_emlx, open_readonly, parse_mailbox_url, MailboxRef};
