//! The recent messages of the chats an agent connection may read. A message of any other chat is
//! dropped as it arrives and never written.

use std::{
    collections::HashMap,
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};

use chrono::{DateTime, TimeDelta, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::sync::{Notify, mpsc};
use utoipa::ToSchema;
use uuid::Uuid;
use whatsapp_rust::{
    Server,
    prelude::{Event as LibraryEvent, EventHandler, EventInterest, EventKind, Jid, wa},
    wacore::{
        proto_helpers::MessageExt,
        types::{events::InboundMessage, message::MessageSource},
    },
};

use super::media::MediaRef;
use crate::{
    agents::Grant,
    crypto::Cipher,
    db::{agent_connections, inbox_messages, message_history, whatsapp_contacts},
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Text,
    Image,
    Video,
    Audio,
    Document,
    Sticker,
    Location,
    Contact,
    Poll,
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

/// Someone's reaction to a kept message
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reaction {
    /// As WhatsApp addressed whoever reacted; empty for the owner
    pub sender_jid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_number: Option<String>,
    #[serde(default)]
    pub from_me: bool,
    pub emoji: String,
}

/// Reactions one message keeps at most; a busy group's oldest go first
const REACTIONS_MAX: usize = 256;

impl Body {
    /// Puts `reaction` in place of the same person's earlier one; an empty emoji takes theirs back
    pub(super) fn react(&mut self, reaction: Reaction) {
        let same = |kept: &Reaction| {
            if reaction.from_me || kept.from_me {
                return reaction.from_me == kept.from_me;
            }
            kept.sender_jid == reaction.sender_jid
                || (kept.sender_number.is_some() && kept.sender_number == reaction.sender_number)
        };
        self.reactions.retain(|kept| !same(kept));
        if !reaction.emoji.is_empty() {
            self.reactions.insert(0, reaction);
            self.reactions.truncate(REACTIONS_MAX);
        }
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

/// # Errors
/// The body couldn't be serialized or sealed.
pub fn seal_body(
    cipher: &Cipher,
    account_id: Uuid,
    chat: (RecipientType, &str),
    message_id: &str,
    body: &Body,
) -> anyhow::Result<Vec<u8>> {
    cipher.encrypt(
        &serde_json::to_vec(body)?,
        &context(account_id, chat, message_id),
    )
}

/// # Errors
/// The body didn't open: another key, another row, or altered.
pub fn open_body(cipher: &Cipher, message: &inbox_messages::Kept) -> anyhow::Result<Body> {
    let recipient_type = chat_type(&message.chat_type)
        .ok_or_else(|| anyhow::anyhow!("unknown chat type {}", message.chat_type))?;
    let body = cipher.decrypt(
        &message.body,
        &context(
            message.account_id,
            (recipient_type, &message.chat_id),
            &message.message_id,
        ),
    )?;
    Ok(serde_json::from_slice(&body)?)
}

fn context(account_id: Uuid, chat: (RecipientType, &str), message_id: &str) -> Vec<u8> {
    [
        b"inbox:".as_slice(),
        account_id.as_bytes(),
        b":",
        chat.0.as_str().as_bytes(),
        b":",
        chat.1.as_bytes(),
        b":",
        message_id.as_bytes(),
    ]
    .concat()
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

#[derive(Default)]
struct Policies {
    /// The grants that read at least one chat
    grants: HashMap<Uuid, Vec<Grant>>,
    /// Only accounts that keep history
    histories: HashMap<Uuid, History>,
}

impl Readers {
    #[must_use]
    pub fn keeps(&self, account_id: Uuid, recipient_type: RecipientType, recipient: &str) -> bool {
        let policies = self.0.read().unwrap_or_else(PoisonError::into_inner);
        policies.histories.contains_key(&account_id)
            || policies.grants.get(&account_id).is_some_and(|grants| {
                grants
                    .iter()
                    .any(|grant| grant.reads(recipient_type, recipient))
            })
    }

    fn keeps_anything(&self, account_id: Uuid) -> bool {
        let policies = self.0.read().unwrap_or_else(PoisonError::into_inner);
        policies.histories.contains_key(&account_id) || policies.grants.contains_key(&account_id)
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
        let mut grants: HashMap<Uuid, Vec<Grant>> = HashMap::new();
        for (account_id, grant) in agent_connections::grants_by_account(pool).await? {
            // A grant that doesn't parse gives no access, so it reads nothing
            if let Ok(grant) = Grant::parse(&grant)
                && grant.reads_any()
            {
                grants.entry(account_id).or_default().push(grant);
            }
        }
        let histories = message_history::by_account(pool)
            .await?
            .into_iter()
            .map(|(account_id, days)| (account_id, History::from_stored(Some(days))))
            .filter(|(_, history)| history.every_chat())
            .collect();
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Policies { grants, histories };
        Ok(())
    }
}

/// A chat as a message names it
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Chat {
    Group(String),
    Number(String),
    /// A direct chat whose number the message didn't carry; the address book may know it
    Lid(String),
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
    cipher: Cipher,
    readers: Readers,
    changes: Changes,
    /// Wakes the history import when a chunk arrives
    imports: Arc<Notify>,
}

impl Inbox {
    /// Starts the writer, the history import, and the task that keeps the permissions current and
    /// the window short
    #[must_use]
    pub fn start(pool: PgPool, cipher: Cipher) -> Self {
        let readers = Readers::default();
        let (changes, incoming) = mpsc::unbounded_channel();
        let imports = Arc::new(Notify::new());
        tokio::spawn(write(
            pool.clone(),
            cipher.clone(),
            readers.clone(),
            incoming,
        ));
        tokio::spawn(keep(pool.clone(), readers.clone()));
        tokio::spawn(history::import(
            pool.clone(),
            cipher.clone(),
            readers.clone(),
            Arc::clone(&imports),
        ));
        tokio::spawn(history::index(pool.clone(), cipher.clone()));
        Self {
            pool,
            cipher,
            readers,
            changes,
            imports,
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
            cipher: self.cipher.clone(),
            readers: self.readers.clone(),
            imports: Arc::clone(&self.imports),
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
        let info = &message.info;
        let chat = chat_of(&info.source)?;
        if !self.kept(&chat) {
            return None;
        }
        Some(match content_of(&message.message) {
            Content::Message {
                kind,
                text,
                file_name,
                reply_to,
                mentions,
                media,
            } => {
                let source = &info.source;
                let number = |jid: &Jid| jid.server.is_pn_family().then(|| jid.user.to_string());
                let sender_number = number(&source.sender)
                    .or_else(|| source.sender_alt.as_ref().and_then(number))
                    .filter(|_| !source.is_from_me);
                let name = info.push_name.trim();
                let sent_at = DateTime::from_timestamp_millis(info.timestamp.as_millis())?;
                Change::Arrived {
                    chat,
                    message_id: info.id.to_string(),
                    from_me: source.is_from_me,
                    sent_at,
                    expires_at: message
                        .ephemeral_expiration
                        .filter(|seconds| *seconds > 0)
                        .map(|seconds| sent_at + TimeDelta::seconds(i64::from(seconds))),
                    body: Body {
                        sender_jid: source.sender.to_non_ad().to_string(),
                        sender_number,
                        sender_name: (!name.is_empty() && !source.is_from_me)
                            .then(|| name.to_owned()),
                        kind,
                        text,
                        file_name,
                        reply_to,
                        mentions,
                        edited: false,
                        media,
                        reactions: Vec::new(),
                    },
                }
            }
            Content::Edit {
                message_id,
                text,
                mentions,
            } => Change::Edited {
                chat,
                message_id,
                text,
                mentions,
            },
            Content::Reaction { message_id, emoji } => {
                let source = &info.source;
                let number = |jid: &Jid| jid.server.is_pn_family().then(|| jid.user.to_string());
                Change::Reacted {
                    chat,
                    message_id,
                    reaction: Reaction {
                        sender_jid: if source.is_from_me {
                            String::new()
                        } else {
                            source.sender.to_non_ad().to_string()
                        },
                        sender_number: number(&source.sender)
                            .or_else(|| source.sender_alt.as_ref().and_then(number))
                            .filter(|_| !source.is_from_me),
                        from_me: source.is_from_me,
                        emoji,
                    },
                }
            }
            Content::Revoke { message_id } => Change::Removed { chat, message_id },
            Content::Nothing => return None,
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

pub(super) fn chat_of_jid(jid: &Jid) -> Option<Chat> {
    if jid.server == Server::Group {
        Some(Chat::Group(jid.to_non_ad().to_string()))
    } else if jid.server.is_pn_family() {
        Some(Chat::Number(jid.user.to_string()))
    } else if jid.server.is_lid_family() {
        Some(Chat::Lid(jid.user.to_string()))
    } else {
        // Statuses, channels and broadcast lists aren't chats
        None
    }
}

fn chat_of(source: &MessageSource) -> Option<Chat> {
    match chat_of_jid(&source.chat)? {
        Chat::Lid(lid) => {
            // The other person's number, when the message carried it beside their LID
            let other = if source.is_from_me {
                source.recipient_alt.as_ref()
            } else {
                source.sender_alt.as_ref()
            };
            Some(
                other
                    .filter(|jid| jid.server.is_pn_family())
                    .map_or(Chat::Lid(lid), |jid| Chat::Number(jid.user.to_string())),
            )
        }
        chat => Some(chat),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Content {
    Message {
        kind: Kind,
        text: Option<String>,
        file_name: Option<String>,
        reply_to: Option<String>,
        mentions: Vec<String>,
        media: Option<Box<MediaRef>>,
    },
    Edit {
        message_id: String,
        text: Option<String>,
        mentions: Vec<String>,
    },
    Revoke {
        message_id: String,
    },
    /// A reaction to `message_id`; an empty emoji takes one back
    Reaction {
        message_id: String,
        emoji: String,
    },
    /// View-once messages, and what WhatsApp sends for its own bookkeeping
    Nothing,
}

pub(super) fn content_of(message: &wa::Message) -> Content {
    use wa::message::protocol_message::Type;

    if message.is_view_once() {
        return Content::Nothing;
    }
    let base = message.get_base_message();
    let filled = |text: Option<&str>| {
        text.map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    if let Some(protocol) = base.protocol_message.as_option() {
        let target = protocol
            .key
            .as_option()
            .and_then(|key| key.id.clone())
            .filter(|id| !id.is_empty());
        return match target {
            Some(message_id) if protocol.r#type == Some(Type::REVOKE) => {
                Content::Revoke { message_id }
            }
            Some(message_id) if protocol.r#type == Some(Type::MESSAGE_EDIT) => {
                let edited = protocol.edited_message.as_option();
                Content::Edit {
                    message_id,
                    text: edited.and_then(|edited| {
                        filled(edited.text_content().or_else(|| edited.get_caption()))
                    }),
                    mentions: mentions_of(edited.and_then(MessageExt::context_info)),
                }
            }
            _ => Content::Nothing,
        };
    }
    if let Some(reaction) = base.reaction_message.as_option() {
        let target = reaction
            .key
            .as_option()
            .and_then(|key| key.id.clone())
            .filter(|id| !id.is_empty());
        return target.map_or(Content::Nothing, |message_id| Content::Reaction {
            message_id,
            emoji: reaction.text.as_deref().map_or("", str::trim).to_owned(),
        });
    }

    let text = filled(base.text_content().or_else(|| base.get_caption()));
    let mut file_name = None;
    let kind = if base.image_message.as_option().is_some() {
        Kind::Image
    } else if base.video_message.as_option().is_some() {
        Kind::Video
    } else if base.audio_message.as_option().is_some() {
        Kind::Audio
    } else if let Some(document) = base.document_message.as_option() {
        file_name = filled(document.file_name.as_deref());
        Kind::Document
    } else if base.sticker_message.as_option().is_some() {
        Kind::Sticker
    } else if base.location_message.as_option().is_some()
        || base.live_location_message.as_option().is_some()
    {
        Kind::Location
    } else if base.contact_message.as_option().is_some()
        || base.contacts_array_message.as_option().is_some()
    {
        Kind::Contact
    } else if base.poll_creation_message.as_option().is_some()
        || base.poll_creation_message_v3.as_option().is_some()
    {
        Kind::Poll
    } else if text.is_some() {
        Kind::Text
    } else {
        return Content::Nothing;
    };
    // A caption carries its context on the picture or file, not on a text
    let context = base.context_info();
    let reply_to = context
        .and_then(|context| context.stanza_id.clone())
        .filter(|id| !id.is_empty());
    Content::Message {
        kind,
        text,
        file_name,
        reply_to,
        mentions: mentions_of(context),
        media: MediaRef::of(base).map(Box::new),
    }
}

fn mentions_of(context: Option<&wa::ContextInfo>) -> Vec<String> {
    context.map_or_else(Vec::new, |context| {
        context
            .mentioned_jid
            .iter()
            .filter(|jid| !jid.is_empty())
            .cloned()
            .collect()
    })
}

async fn write(
    pool: PgPool,
    cipher: Cipher,
    readers: Readers,
    mut incoming: mpsc::UnboundedReceiver<(Uuid, Change)>,
) {
    while let Some((account_id, change)) = incoming.recv().await {
        if let Err(error) = apply(&pool, &cipher, &readers, account_id, change).await {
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

pub(super) async fn apply(
    pool: &PgPool,
    cipher: &Cipher,
    readers: &Readers,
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
            mut body,
        } => {
            let Some((recipient_type, id)) = kept(pool, readers, account_id, chat).await? else {
                return Ok(());
            };
            if body.sender_number.is_none() && !from_me {
                body.sender_number =
                    sender_number(pool, account_id, (recipient_type, &id), &body.sender_jid)
                        .await?;
            }
            let sealed = seal_body(
                cipher,
                account_id,
                (recipient_type, &id),
                &message_id,
                &body,
            )?;
            let terms = terms::of_body(cipher, account_id, &body);
            inbox_messages::save(
                pool,
                inbox_messages::NewMessage {
                    account_id,
                    chat_type: recipient_type.as_str(),
                    chat_id: &id,
                    message_id: &message_id,
                    from_me,
                    sent_at,
                    expires_at,
                    body: &sealed,
                    terms: &terms,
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
            let edit = move |body: &mut Body| {
                body.text = text;
                body.mentions = mentions;
                body.edited = true;
            };
            rewrite(pool, cipher, readers, (account_id, chat), &message_id, edit).await?;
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
            let react = move |body: &mut Body| body.react(reaction);
            rewrite(
                pool,
                cipher,
                readers,
                (account_id, chat),
                &message_id,
                react,
            )
            .await?;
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

/// Changes a kept message in place and seals it again, if its chat is kept and it is
async fn rewrite(
    pool: &PgPool,
    cipher: &Cipher,
    readers: &Readers,
    (account_id, chat): (Uuid, Chat),
    message_id: &str,
    change: impl FnOnce(&mut Body) + Send,
) -> anyhow::Result<()> {
    let Some((recipient_type, id)) = kept(pool, readers, account_id, chat).await? else {
        return Ok(());
    };
    let kind = recipient_type.as_str();
    let Some(kept) =
        inbox_messages::find_in_account(pool, account_id, kind, &id, message_id).await?
    else {
        return Ok(());
    };
    let mut body = open_body(cipher, &kept)?;
    change(&mut body);
    let sealed = seal_body(cipher, account_id, (recipient_type, &id), message_id, &body)?;
    let terms = terms::of_body(cipher, account_id, &body);
    inbox_messages::replace_body(pool, &kept, &sealed, &terms).await?;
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
