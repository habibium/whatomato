//! The recent messages of the chats an agent connection may read. A message of any other chat is
//! dropped as it arrives and never written.

use std::{
    collections::HashMap,
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};

use anyhow::Context as _;
use chrono::{DateTime, TimeDelta, Utc};
pub(super) use message::Chat;
pub use message::{Kind, Reaction};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::sync::mpsc;
use utoipa::ToSchema;
use uuid::Uuid;
use whatsapp_core::message::{self, Live, Record, chat_of_jid, read_live};
use whatsapp_rust::{
    prelude::{Event as LibraryEvent, EventHandler, EventInterest, EventKind, Jid},
    wacore::types::events::InboundMessage,
};

use super::{
    arrivals::{Arrivals, ChatKey},
    media::MediaRef,
};
use crate::{
    agents::Grant,
    crypto::Cipher,
    db::{inbox_keys, inbox_messages, inbox_seals, message_history, whatsapp_contacts},
    inbox_key::{self, InboxKey, SealRef},
    scheduler::RecipientType,
};

pub mod history;
pub mod terms;

/// How long a message is kept for an owner who doesn't keep every chat
pub const WINDOW_DAYS: i32 = 7;
/// How soon a changed permission reaches capture
const RELOAD_EVERY: Duration = Duration::from_secs(15);
/// The sweep runs once in this many reloads
const SWEEP_EVERY: u32 = 20;

/// What an owner keeps: `off` keeps only the chats some connection may read, for 7 days; the
/// others keep every chat, the phone's history included.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum History {
    #[default]
    Off,
    Days(u32),
    All,
}

impl History {
    pub const DAYS_MAX: u32 = 3650;

    /// As [`message_history::find`] answers
    #[must_use]
    pub fn from_stored(stored: Option<Option<i32>>) -> Self {
        match stored {
            None => Self::Off,
            Some(None) => Self::All,
            Some(Some(days)) => u32::try_from(days).map_or(Self::Off, Self::Days),
        }
    }

    /// As [`message_history::save`] takes it; `None` for `Off`, which has no row
    #[must_use]
    pub fn to_stored(self) -> Option<Option<i32>> {
        match self {
            Self::Off => None,
            Self::Days(days) => Some(Some(i32::try_from(days).unwrap_or(i32::MAX))),
            Self::All => Some(None),
        }
    }

    #[must_use]
    pub const fn every_chat(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// The oldest a kept message may be; `None` keeps everything
    #[must_use]
    pub fn since(self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let days = match self {
            Self::Off => WINDOW_DAYS.into(),
            Self::Days(days) => i64::from(days),
            Self::All => return None,
        };
        now.checked_sub_signed(TimeDelta::days(days))
    }
}

/// Sender and text copied onto a delivery so the queue can quote or react after this request.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeldQuote {
    pub sender_jid: String,
    /// Whether the owner sent the message a reaction points at
    pub from_me: bool,
    pub text: Option<String>,
}

fn held_context(delivery_id: Uuid) -> Vec<u8> {
    [b"quote:".as_slice(), delivery_id.as_bytes()].concat()
}

/// # Errors
/// The snapshot couldn't be sealed.
pub fn seal_held_quote(
    cipher: &Cipher,
    delivery_id: Uuid,
    quote: &HeldQuote,
) -> anyhow::Result<Vec<u8>> {
    cipher.encrypt(&serde_json::to_vec(quote)?, &held_context(delivery_id))
}

/// # Errors
/// The snapshot didn't open.
pub fn open_held_quote(
    cipher: &Cipher,
    delivery_id: Uuid,
    sealed: &[u8],
) -> anyhow::Result<HeldQuote> {
    let plain = cipher.decrypt(sealed, &held_context(delivery_id))?;
    Ok(serde_json::from_slice(&plain)?)
}

/// A later edit of a kept message. Sealed on its own, so capture never opens the original.
#[derive(Serialize, Deserialize)]
struct TextEdit {
    text: Option<String>,
    mentions: Vec<String>,
}

/// The sealed part of a kept message
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Body {
    /// As WhatsApp addressed the sender, which a quoted reply needs
    pub sender_jid: String,
    pub sender_number: Option<String>,
    /// The name the sender gave themselves
    pub sender_name: Option<String>,
    pub kind: Kind,
    /// The text, or a caption
    pub text: Option<String>,
    pub file_name: Option<String>,
    /// The id of the message this one answers
    pub reply_to: Option<String>,
    /// Who it tags, as WhatsApp addressed them
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub edited: bool,
    /// Where to fetch its picture or file from
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<Box<MediaRef>>,
    /// One per person who reacted, the latest first
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<Reaction>,
}

impl From<Record> for Body {
    fn from(record: Record) -> Self {
        Self {
            sender_jid: record.sender_jid,
            sender_number: record.sender_number,
            sender_name: record.sender_name,
            kind: record.kind,
            text: record.text,
            file_name: record.file_name,
            reply_to: record.reply_to,
            mentions: record.mentions,
            edited: record.edited,
            media: record.media,
            reactions: record.reactions,
        }
    }
}

impl Body {
    /// Puts `reaction` in place of the same person's earlier one; an empty emoji takes theirs back
    pub(super) fn react(&mut self, reaction: Reaction) {
        message::apply_reaction(&mut self.reactions, reaction);
    }

    /// A text the owner sent from this device
    pub(super) const fn sent(
        sender_jid: String,
        text: String,
        reply_to: Option<String>,
        mentions: Vec<String>,
    ) -> Self {
        Self {
            sender_jid,
            sender_number: None,
            sender_name: None,
            kind: Kind::Text,
            text: Some(text),
            file_name: None,
            reply_to,
            mentions,
            edited: false,
            media: None,
            reactions: Vec::new(),
        }
    }
}

fn bound<'a>(
    message: &'a inbox_messages::Kept,
    connection_id: Uuid,
    kind: &'a str,
    seq: i32,
) -> SealRef<'a> {
    SealRef {
        account_id: message.account_id,
        chat_type: &message.chat_type,
        chat_id: &message.chat_id,
        message_id: &message.message_id,
        connection_id,
        kind,
        seq,
    }
}

/// Opens a message this connection was sealed to, overlaying a later edit and folding reactions.
///
/// # Errors
/// A seal didn't open, or the plaintext wasn't a message.
pub(crate) fn open_message(
    key: &InboxKey,
    connection_id: Uuid,
    message: &inbox_messages::Kept,
    parts: &[inbox_seals::Part],
) -> anyhow::Result<Body> {
    let same = |part: &&inbox_seals::Part| {
        part.chat_type == message.chat_type
            && part.chat_id == message.chat_id
            && part.message_id == message.message_id
    };
    let body_seal = parts
        .iter()
        .find(|part| same(part) && part.kind == "body")
        .context("kept message has no body seal")?;
    let plain = key.open_seal(
        bound(message, connection_id, "body", body_seal.seq),
        &body_seal.sealed,
    )?;
    let mut body: Body = serde_json::from_slice(&plain)?;
    if let Some(edit) = parts
        .iter()
        .filter(|part| same(part) && part.kind == "edit")
        .max_by_key(|part| part.seq)
    {
        let plain = key.open_seal(
            bound(message, connection_id, "edit", edit.seq),
            &edit.sealed,
        )?;
        let edit: TextEdit = serde_json::from_slice(&plain)?;
        body.text = edit.text;
        body.mentions = edit.mentions;
        body.edited = true;
    }
    let mut reactions: Vec<&inbox_seals::Part> = parts
        .iter()
        .filter(|part| same(part) && part.kind == "reaction")
        .collect();
    reactions.sort_by_key(|part| part.seq);
    for part in reactions {
        let plain = key.open_seal(
            bound(message, connection_id, "reaction", part.seq),
            &part.sealed,
        )?;
        body.react(serde_json::from_slice(&plain)?);
    }
    Ok(body)
}

fn chat_type(stored: &str) -> Option<RecipientType> {
    match stored {
        "contact" => Some(RecipientType::Contact),
        "group" => Some(RecipientType::Group),
        _ => None,
    }
}

/// Which chats each WhatsApp account keeps: those its grants read, or every one while its owner
/// keeps history. Held in memory so the receive path decides without a query.
#[derive(Clone, Default)]
pub struct Readers(Arc<RwLock<Policies>>);

struct Reader {
    connection_id: Uuid,
    public_key: Vec<u8>,
    grant: Grant,
}

struct OwnerKey {
    user_id: Uuid,
    public_key: Vec<u8>,
}

impl Policies {
    fn keeps_every(&self, account_id: Uuid) -> bool {
        self.histories.contains_key(&account_id) && self.owners.contains_key(&account_id)
    }
}

#[derive(Default)]
struct Policies {
    /// Connections that read at least one chat, with the public key capture seals to
    readers: HashMap<Uuid, Vec<Reader>>,
    /// Only accounts that keep history
    histories: HashMap<Uuid, History>,
    /// The owner's public key, keyed by WhatsApp account
    owners: HashMap<Uuid, OwnerKey>,
}

impl Readers {
    #[must_use]
    pub fn keeps(&self, account_id: Uuid, recipient_type: RecipientType, recipient: &str) -> bool {
        let policies = self.0.read().unwrap_or_else(PoisonError::into_inner);
        policies.keeps_every(account_id)
            || policies.readers.get(&account_id).is_some_and(|readers| {
                readers
                    .iter()
                    .any(|reader| reader.grant.reads(recipient_type, recipient))
            })
    }

    /// The owner key capture seals to, when this account has one.
    fn owner(&self, account_id: Uuid) -> Option<(Uuid, Vec<u8>)> {
        let policies = self.0.read().unwrap_or_else(PoisonError::into_inner);
        policies
            .owners
            .get(&account_id)
            .map(|owner| (owner.user_id, owner.public_key.clone()))
    }

    /// Public keys to seal a new message to
    fn recipients(
        &self,
        account_id: Uuid,
        recipient_type: RecipientType,
        recipient: &str,
    ) -> Vec<(Uuid, Vec<u8>)> {
        let policies = self.0.read().unwrap_or_else(PoisonError::into_inner);
        policies.readers.get(&account_id).map_or_default(|readers| {
            readers
                .iter()
                .filter(|reader| reader.grant.reads(recipient_type, recipient))
                .filter(|reader| !reader.public_key.is_empty())
                .map(|reader| (reader.connection_id, reader.public_key.clone()))
                .collect()
        })
    }

    fn keeps_anything(&self, account_id: Uuid) -> bool {
        let policies = self.0.read().unwrap_or_else(PoisonError::into_inner);
        policies.readers.contains_key(&account_id)
    }

    #[must_use]
    pub fn history(&self, account_id: Uuid) -> History {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .histories
            .get(&account_id)
            .copied()
            .unwrap_or_default()
    }

    /// Takes an owner's new choice at once, ahead of the next reload
    pub fn set_history(&self, account_id: Uuid, history: History) {
        let mut policies = self.0.write().unwrap_or_else(PoisonError::into_inner);
        if history.every_chat() {
            policies.histories.insert(account_id, history);
        } else {
            policies.histories.remove(&account_id);
        }
    }

    /// Reads every connection's permissions and every owner's history choice again
    ///
    /// # Errors
    /// They couldn't be read; the list stays as it was.
    pub async fn reload(&self, pool: &PgPool) -> sqlx::Result<()> {
        let mut readers: HashMap<Uuid, Vec<Reader>> = HashMap::new();
        for row in inbox_keys::recipients(pool).await? {
            // A grant that doesn't parse gives no access, so it reads nothing
            if let Ok(grant) = Grant::parse(&row.grant)
                && grant.reads_any()
            {
                readers.entry(row.account_id).or_default().push(Reader {
                    connection_id: row.connection_id,
                    public_key: row.public_key,
                    grant,
                });
            }
        }
        let histories = message_history::by_account(pool)
            .await?
            .into_iter()
            .map(|(account_id, days)| (account_id, History::from_stored(Some(days))))
            .filter(|(_, history)| history.every_chat())
            .collect();
        let owners = crate::db::owner_keys::public_keys_by_account(pool)
            .await?
            .into_iter()
            .map(|key| {
                (
                    key.account_id,
                    OwnerKey {
                        user_id: key.user_id,
                        public_key: key.public_key,
                    },
                )
            })
            .collect();
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Policies {
            readers,
            histories,
            owners,
        };
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Change {
    Arrived {
        chat: Chat,
        message_id: String,
        from_me: bool,
        sent_at: DateTime<Utc>,
        expires_at: Option<DateTime<Utc>>,
        body: Body,
    },
    Edited {
        chat: Chat,
        message_id: String,
        text: Option<String>,
        mentions: Vec<String>,
    },
    Reacted {
        chat: Chat,
        /// The message reacted to
        message_id: String,
        reaction: Reaction,
    },
    Removed {
        chat: Chat,
        message_id: String,
    },
    ChatRemoved {
        chat: Chat,
    },
}

pub(super) type Changes = mpsc::UnboundedSender<(Uuid, Change)>;

/// What capture shares across accounts
#[derive(Clone)]
pub struct Inbox {
    pool: PgPool,
    readers: Readers,
    changes: Changes,
}

impl Inbox {
    /// Starts the writer and the task that keeps the permissions current and the window short
    #[must_use]
    pub fn start(pool: PgPool, arrivals: Arrivals) -> Self {
        let readers = Readers::default();
        let (changes, incoming) = mpsc::unbounded_channel();
        tokio::spawn(write(pool.clone(), readers.clone(), arrivals, incoming));
        tokio::spawn(keep(pool.clone(), readers.clone()));
        Self {
            pool,
            readers,
            changes,
        }
    }

    #[must_use]
    pub const fn readers(&self) -> &Readers {
        &self.readers
    }

    /// Holds an account's history chunks for the import
    pub(super) fn capture(&self, account_id: Uuid) -> history::Capture {
        history::Capture {
            account_id,
            pool: self.pool.clone(),
            readers: self.readers.clone(),
        }
    }

    /// Acknowledges an account's history without looking at it, unless its owner keeps history
    pub(super) fn admission(&self, account_id: Uuid) -> history::Admission {
        history::Admission {
            account_id,
            readers: self.readers.clone(),
        }
    }

    /// Keeps a text this device sent, if some connection may read its chat
    pub(super) fn sent(&self, account_id: Uuid, chat: &Jid, message_id: &str, body: Body) {
        let Some(chat) = chat_of_jid(chat) else {
            return;
        };
        let change = Change::Arrived {
            chat,
            message_id: message_id.to_owned(),
            from_me: true,
            sent_at: Utc::now(),
            expires_at: None,
            body,
        };
        // Fails only once the writer has gone, at shutdown
        let _ = self.changes.send((account_id, change));
    }

    /// Keeps a reaction this device sent, if the message it reacts to is kept
    pub(super) fn reacted(&self, account_id: Uuid, chat: &Jid, message_id: &str, emoji: String) {
        let Some(chat) = chat_of_jid(chat) else {
            return;
        };
        let change = Change::Reacted {
            chat,
            message_id: message_id.to_owned(),
            reaction: Reaction {
                sender_jid: String::new(),
                sender_number: None,
                from_me: true,
                emoji,
            },
        };
        let _ = self.changes.send((account_id, change));
    }

    pub(super) fn feed(&self, account_id: Uuid) -> Feed {
        Feed {
            account_id,
            readers: self.readers.clone(),
            changes: self.changes.clone(),
        }
    }
}

/// Hands over the messages of readable chats as they arrive. Like the contacts feed it runs inline
/// on the dispatch path, where no event is dropped under load.
pub(super) struct Feed {
    account_id: Uuid,
    readers: Readers,
    changes: Changes,
}

impl Feed {
    fn kept(&self, chat: &Chat) -> bool {
        match chat {
            Chat::Group(id) => self
                .readers
                .keeps(self.account_id, RecipientType::Group, id),
            Chat::Number(number) => {
                self.readers
                    .keeps(self.account_id, RecipientType::Contact, number)
            }
            // The writer looks the number up, then asks again
            Chat::Lid(_) => self.readers.keeps_anything(self.account_id),
        }
    }

    fn captured(&self, message: &InboundMessage) -> Option<Change> {
        let (chat, live) = read_live(message)?;
        if !self.kept(&chat) {
            return None;
        }
        Some(match live {
            Live::Arrived {
                message_id,
                from_me,
                sent_at,
                expires_at,
                record,
            } => Change::Arrived {
                chat,
                message_id,
                from_me,
                sent_at,
                expires_at,
                body: record.into(),
            },
            Live::Edited {
                message_id,
                text,
                mentions,
            } => Change::Edited {
                chat,
                message_id,
                text,
                mentions,
            },
            Live::Reacted {
                message_id,
                reaction,
            } => Change::Reacted {
                chat,
                message_id,
                reaction,
            },
            Live::Removed { message_id } => Change::Removed { chat, message_id },
        })
    }

    fn removed(&self, jid: &Jid, message_id: Option<&str>) -> Option<Change> {
        let chat = chat_of_jid(jid)?;
        if !self.readers.keeps_anything(self.account_id) {
            return None;
        }
        Some(match message_id {
            Some(message_id) => Change::Removed {
                chat,
                message_id: message_id.to_owned(),
            },
            None => Change::ChatRemoved { chat },
        })
    }
}

impl EventHandler for Feed {
    fn handle_event(&self, event: Arc<LibraryEvent>) {
        // A send fails only once the writer has gone, at shutdown
        match &*event {
            LibraryEvent::Messages(batch) => {
                for change in batch.iter().filter_map(|message| self.captured(message)) {
                    let _ = self.changes.send((self.account_id, change));
                }
            }
            LibraryEvent::DeleteChatUpdate(update) => {
                if let Some(change) = self.removed(&update.jid, None) {
                    let _ = self.changes.send((self.account_id, change));
                }
            }
            LibraryEvent::ClearChatUpdate(update) => {
                if let Some(change) = self.removed(&update.jid, None) {
                    let _ = self.changes.send((self.account_id, change));
                }
            }
            LibraryEvent::DeleteMessageForMeUpdate(update) => {
                if let Some(change) = self.removed(&update.chat_jid, Some(&update.message_id)) {
                    let _ = self.changes.send((self.account_id, change));
                }
            }
            _ => {}
        }
    }

    fn interest(&self) -> EventInterest {
        EventInterest::of(&[
            EventKind::Messages,
            EventKind::DeleteChatUpdate,
            EventKind::ClearChatUpdate,
            EventKind::DeleteMessageForMeUpdate,
        ])
    }
}

async fn write(
    pool: PgPool,
    readers: Readers,
    arrivals: Arrivals,
    mut incoming: mpsc::UnboundedReceiver<(Uuid, Change)>,
) {
    while let Some((account_id, change)) = incoming.recv().await {
        if let Err(error) = apply(&pool, &readers, &arrivals, account_id, change).await {
            tracing::warn!(%account_id, "couldn't keep a WhatsApp message: {error:#}");
        }
    }
}

/// The chat as a grant names it, if its account keeps it
async fn kept(
    pool: &PgPool,
    readers: &Readers,
    account_id: Uuid,
    chat: Chat,
) -> sqlx::Result<Option<(RecipientType, String)>> {
    Ok(named(pool, account_id, chat)
        .await?
        .filter(|(recipient_type, id)| readers.keeps(account_id, *recipient_type, id)))
}

struct Arrival {
    chat: Chat,
    message_id: String,
    from_me: bool,
    sent_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
    body: Body,
}

async fn keep_arrived(
    pool: &PgPool,
    readers: &Readers,
    arrivals: &Arrivals,
    account_id: Uuid,
    arrival: Arrival,
) -> anyhow::Result<()> {
    let Arrival {
        chat,
        message_id,
        from_me,
        sent_at,
        expires_at,
        mut body,
    } = arrival;
    let Some((recipient_type, id)) = kept(pool, readers, account_id, chat).await? else {
        return Ok(());
    };
    if body.sender_number.is_none() && !from_me {
        body.sender_number =
            sender_number(pool, account_id, (recipient_type, &id), &body.sender_jid).await?;
    }
    let recipients = readers.recipients(account_id, recipient_type, &id);
    let owner = readers.owner(account_id);
    if recipients.is_empty() && owner.is_none() {
        return Ok(());
    }
    let inserted = inbox_messages::save(
        pool,
        inbox_messages::NewMessage {
            account_id,
            chat_type: recipient_type.as_str(),
            chat_id: &id,
            message_id: &message_id,
            from_me,
            sent_at,
            expires_at,
        },
    )
    .await?;
    if !inserted {
        return Ok(());
    }
    let plaintext = serde_json::to_vec(&body)?;
    for (connection_id, public_key) in recipients {
        let sealed = inbox_key::seal(
            &public_key,
            SealRef {
                account_id,
                chat_type: recipient_type.as_str(),
                chat_id: &id,
                message_id: &message_id,
                connection_id,
                kind: "body",
                seq: 0,
            },
            &plaintext,
        )?;
        inbox_seals::insert_body(
            pool,
            account_id,
            recipient_type.as_str(),
            &id,
            &message_id,
            inbox_seals::NewSeal {
                connection_id,
                kind: "body",
                seq: 0,
                sealed: &sealed,
            },
        )
        .await?;
    }
    if let Some((user_id, public_key)) = owner {
        seal_for_owner(
            pool,
            OwnerPart {
                user_id,
                public_key: &public_key,
                account_id,
                chat_type: recipient_type.as_str(),
                chat_id: &id,
                message_id: &message_id,
                kind: "body",
                seq: 0,
                plaintext: &plaintext,
            },
        )
        .await?;
    }
    arrivals.notify(&ChatKey {
        account_id,
        chat_type: recipient_type.as_str().to_owned(),
        chat_id: id,
    });
    Ok(())
}

pub(super) async fn apply(
    pool: &PgPool,
    readers: &Readers,
    arrivals: &Arrivals,
    account_id: Uuid,
    change: Change,
) -> anyhow::Result<()> {
    match change {
        Change::Arrived {
            chat,
            message_id,
            from_me,
            sent_at,
            expires_at,
            body,
        } => {
            keep_arrived(
                pool,
                readers,
                arrivals,
                account_id,
                Arrival {
                    chat,
                    message_id,
                    from_me,
                    sent_at,
                    expires_at,
                    body,
                },
            )
            .await?;
        }
        Change::Edited {
            chat,
            message_id,
            text,
            mentions,
        } => {
            seal_edit(pool, readers, account_id, chat, &message_id, text, mentions).await?;
        }
        Change::Reacted {
            chat,
            message_id,
            mut reaction,
        } => {
            if reaction.sender_number.is_none()
                && !reaction.from_me
                && let Some((recipient_type, id)) = named(pool, account_id, chat.clone()).await?
            {
                reaction.sender_number = sender_number(
                    pool,
                    account_id,
                    (recipient_type, &id),
                    &reaction.sender_jid,
                )
                .await?;
            }
            seal_reaction(pool, readers, account_id, chat, &message_id, &reaction).await?;
        }
        // Removals don't ask who may read: what was kept goes either way
        Change::Removed { chat, message_id } => {
            if let Some((recipient_type, id)) = named(pool, account_id, chat).await? {
                inbox_messages::remove(pool, account_id, recipient_type.as_str(), &id, &message_id)
                    .await?;
            }
        }
        Change::ChatRemoved { chat } => {
            if let Some((recipient_type, id)) = named(pool, account_id, chat).await? {
                inbox_messages::remove_chat(pool, account_id, recipient_type.as_str(), &id).await?;
            }
        }
    }
    Ok(())
}

/// Seals an edit to each connection that can already open the message. The new text arrives in
/// the event, so the stored body is never opened.
async fn seal_edit(
    pool: &PgPool,
    readers: &Readers,
    account_id: Uuid,
    chat: Chat,
    message_id: &str,
    text: Option<String>,
    mentions: Vec<String>,
) -> anyhow::Result<()> {
    let Some((recipient_type, id)) = kept(pool, readers, account_id, chat).await? else {
        return Ok(());
    };
    let holders =
        inbox_seals::holders(pool, account_id, recipient_type.as_str(), &id, message_id).await?;
    let plaintext = serde_json::to_vec(&TextEdit { text, mentions })?;
    for holder in holders {
        let sealed = inbox_key::seal(
            &holder.public_key,
            SealRef {
                account_id,
                chat_type: recipient_type.as_str(),
                chat_id: &id,
                message_id,
                connection_id: holder.connection_id,
                kind: "edit",
                seq: 0,
            },
            &plaintext,
        )?;
        inbox_seals::upsert_edit(
            pool,
            account_id,
            recipient_type.as_str(),
            &id,
            message_id,
            inbox_seals::NewSeal {
                connection_id: holder.connection_id,
                kind: "edit",
                seq: 0,
                sealed: &sealed,
            },
        )
        .await?;
    }
    if let Some((user_id, public_key)) = readers.owner(account_id)
        && crate::db::owner_seals::has_body(
            pool,
            account_id,
            recipient_type.as_str(),
            &id,
            message_id,
            user_id,
        )
        .await?
    {
        seal_for_owner(
            pool,
            OwnerPart {
                user_id,
                public_key: &public_key,
                account_id,
                chat_type: recipient_type.as_str(),
                chat_id: &id,
                message_id,
                kind: "edit",
                seq: 0,
                plaintext: &plaintext,
            },
        )
        .await?;
    }
    Ok(())
}

async fn seal_reaction(
    pool: &PgPool,
    readers: &Readers,
    account_id: Uuid,
    chat: Chat,
    message_id: &str,
    reaction: &Reaction,
) -> anyhow::Result<()> {
    let Some((recipient_type, id)) = kept(pool, readers, account_id, chat).await? else {
        return Ok(());
    };
    let holders =
        inbox_seals::holders(pool, account_id, recipient_type.as_str(), &id, message_id).await?;
    let plaintext = serde_json::to_vec(reaction)?;
    for holder in holders {
        let seq = inbox_seals::next_reaction_seq(
            pool,
            account_id,
            recipient_type.as_str(),
            &id,
            message_id,
            holder.connection_id,
        )
        .await?;
        let sealed = inbox_key::seal(
            &holder.public_key,
            SealRef {
                account_id,
                chat_type: recipient_type.as_str(),
                chat_id: &id,
                message_id,
                connection_id: holder.connection_id,
                kind: "reaction",
                seq,
            },
            &plaintext,
        )?;
        inbox_seals::insert_body(
            pool,
            account_id,
            recipient_type.as_str(),
            &id,
            message_id,
            inbox_seals::NewSeal {
                connection_id: holder.connection_id,
                kind: "reaction",
                seq,
                sealed: &sealed,
            },
        )
        .await?;
    }
    if let Some((user_id, public_key)) = readers.owner(account_id)
        && crate::db::owner_seals::has_body(
            pool,
            account_id,
            recipient_type.as_str(),
            &id,
            message_id,
            user_id,
        )
        .await?
    {
        let seq = crate::db::owner_seals::next_reaction_seq(
            pool,
            account_id,
            recipient_type.as_str(),
            &id,
            message_id,
            user_id,
        )
        .await?;
        seal_for_owner(
            pool,
            OwnerPart {
                user_id,
                public_key: &public_key,
                account_id,
                chat_type: recipient_type.as_str(),
                chat_id: &id,
                message_id,
                kind: "reaction",
                seq,
                plaintext: &plaintext,
            },
        )
        .await?;
    }
    Ok(())
}

struct OwnerPart<'a> {
    user_id: Uuid,
    public_key: &'a [u8],
    account_id: Uuid,
    chat_type: &'a str,
    chat_id: &'a str,
    message_id: &'a str,
    kind: &'a str,
    seq: i32,
    plaintext: &'a [u8],
}

/// Owner seals use the user id where a connection seal uses the connection id.
async fn seal_for_owner(pool: &PgPool, part: OwnerPart<'_>) -> anyhow::Result<()> {
    let sealed = inbox_key::seal(
        part.public_key,
        SealRef {
            account_id: part.account_id,
            chat_type: part.chat_type,
            chat_id: part.chat_id,
            message_id: part.message_id,
            connection_id: part.user_id,
            kind: part.kind,
            seq: part.seq,
        },
        part.plaintext,
    )?;
    crate::db::owner_seals::insert(
        pool,
        crate::db::owner_seals::NewSeal {
            account_id: part.account_id,
            chat_type: part.chat_type,
            chat_id: part.chat_id,
            message_id: part.message_id,
            user_id: part.user_id,
            kind: part.kind,
            seq: part.seq,
            sealed: &sealed,
        },
    )
    .await?;
    Ok(())
}

/// Who wrote a message someone else sent, when the message didn't say
async fn sender_number(
    pool: &PgPool,
    account_id: Uuid,
    (recipient_type, id): (RecipientType, &str),
    sender_jid: &str,
) -> sqlx::Result<Option<String>> {
    Ok(match recipient_type {
        // In a chat with one person, whoever isn't the owner is that person
        RecipientType::Contact => Some(id.to_owned()),
        RecipientType::Group => match sender_jid.strip_suffix("@lid") {
            Some(lid) => whatsapp_contacts::number_of_lid(pool, account_id, lid).await?,
            None => None,
        },
    })
}

async fn named(
    pool: &PgPool,
    account_id: Uuid,
    chat: Chat,
) -> sqlx::Result<Option<(RecipientType, String)>> {
    Ok(match chat {
        Chat::Group(id) => Some((RecipientType::Group, id)),
        Chat::Number(number) => Some((RecipientType::Contact, number)),
        Chat::Lid(lid) => whatsapp_contacts::number_of_lid(pool, account_id, &lid)
            .await?
            .map(|number| (RecipientType::Contact, number)),
    })
}

async fn keep(pool: PgPool, readers: Readers) {
    let mut interval = tokio::time::interval(RELOAD_EVERY);
    let mut reloads = 0_u32;
    loop {
        interval.tick().await;
        if let Err(error) = readers.reload(&pool).await {
            // Sweeping against a stale list could drop a chat that may be read again
            tracing::warn!(?error, "couldn't read which chats agents may read");
            continue;
        }
        if reloads.is_multiple_of(SWEEP_EVERY)
            && let Err(error) = sweep(&pool, &readers).await
        {
            tracing::warn!(?error, "couldn't sweep kept WhatsApp messages");
        }
        reloads = reloads.wrapping_add(1);
    }
}

/// Drops what is older than its account keeps, and every chat its account no longer keeps
pub(super) async fn sweep(pool: &PgPool, readers: &Readers) -> sqlx::Result<()> {
    inbox_messages::sweep(pool, WINDOW_DAYS).await?;
    for (account_id, kind, id) in inbox_messages::kept_chats(pool).await? {
        let unread = chat_type(&kind)
            .is_none_or(|recipient_type| !readers.keeps(account_id, recipient_type, &id));
        if unread {
            inbox_messages::remove_chat(pool, account_id, &kind, &id).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
