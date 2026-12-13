//! The phone's message history.
//!
//! WhatsApp sends it in chunks once the device links. The chunk is parsed while it is in memory
//! and each message is sealed to the connections that may already read its chat. The raw chunk is
//! not stored: a crash before that write loses it, the same as a live message.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use chrono::Utc;
use sqlx::PgPool;
use uuid::Uuid;
use whatsapp_core::history::{Imported, parse};
use whatsapp_rust::{
    Client, HistorySyncAdmission, HistorySyncCaptureHook, HistorySyncDecision, HistorySyncMetadata,
    prelude::wa,
};

use super::{Body, Chat, Readers, named};
use crate::{
    db::{inbox_messages, inbox_seals, whatsapp_accounts},
    inbox_key::{self, SealRef},
    scheduler::RecipientType,
};

/// Messages written in one statement
const BATCH: usize = 500;

/// Parses history while the chunk is still in memory
pub struct Capture {
    pub(super) account_id: Uuid,
    pub(super) pool: PgPool,
    pub(super) readers: Readers,
}

#[async_trait::async_trait]
impl HistorySyncCaptureHook for Capture {
    async fn on_history_sync(
        &self,
        _client: Arc<Client>,
        message_id: &str,
        sync_type: Option<wa::message::HistorySyncType>,
        compressed: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use wa::message::HistorySyncType;

        let holds_messages = matches!(
            sync_type,
            Some(
                HistorySyncType::INITIAL_BOOTSTRAP
                    | HistorySyncType::FULL
                    | HistorySyncType::RECENT
                    | HistorySyncType::ON_DEMAND
            )
        );
        if !holds_messages || !self.readers.history(self.account_id).every_chat() {
            return Ok(());
        }
        if let Err(error) = import_compressed(
            &self.pool,
            &self.readers,
            self.account_id,
            compressed.to_vec(),
        )
        .await
        {
            tracing::warn!(
                account_id = %self.account_id,
                message_id,
                "couldn't keep WhatsApp history: {error:#}"
            );
        }
        Ok(())
    }
}

/// Parses `compressed` and seals the messages a connection can already read.
pub(super) async fn import_compressed(
    pool: &PgPool,
    readers: &Readers,
    account_id: Uuid,
    compressed: Vec<u8>,
) -> anyhow::Result<u64> {
    if !readers.history(account_id).every_chat() {
        return Ok(0);
    }
    let own = whatsapp_accounts::phone_number(pool, account_id)
        .await?
        .map_or_default(|number| format!("{number}@s.whatsapp.net"));
    let since = readers.history(account_id).since(Utc::now());
    let parsed = tokio::task::spawn_blocking(move || parse(&compressed, since, &own)).await?;
    let parsed = match parsed {
        Ok(parsed) => parsed,
        Err(error) => {
            tracing::warn!(%account_id, "dropped WhatsApp history that didn't parse: {error}");
            return Ok(0);
        }
    };
    let imported = keep(pool, readers, account_id, parsed.messages).await?;
    whatsapp_accounts::add_history_import(
        pool,
        account_id,
        parsed
            .progress
            .and_then(|progress| i32::try_from(progress).ok()),
        i64::try_from(imported).unwrap_or(i64::MAX),
    )
    .await?;
    Ok(imported)
}

/// Acknowledges history unread for an owner who doesn't keep it, as skipping it always did
pub struct Admission {
    pub(super) account_id: Uuid,
    pub(super) readers: Readers,
}

impl HistorySyncAdmission for Admission {
    fn decide(&self, _metadata: &HistorySyncMetadata<'_>) -> HistorySyncDecision {
        if self.readers.history(self.account_id).every_chat() {
            HistorySyncDecision::Accept
        } else {
            HistorySyncDecision::RejectAndAcknowledge
        }
    }
}

/// Seals and writes imported messages, and says how many weren't kept already
async fn keep(
    pool: &PgPool,
    readers: &Readers,
    account_id: Uuid,
    messages: Vec<Imported>,
) -> anyhow::Result<u64> {
    let mut names: HashMap<String, Option<String>> = HashMap::new();
    let mut named_messages = Vec::with_capacity(messages.len());
    for mut message in messages {
        let chat = match &message.chat {
            Chat::Lid(lid) => {
                let Some(number) = number_of(pool, account_id, lid, &mut names).await? else {
                    continue;
                };
                (RecipientType::Contact, number)
            }
            Chat::Number(number) => (RecipientType::Contact, number.clone()),
            Chat::Group(id) => (RecipientType::Group, id.clone()),
        };
        if !message.from_me && message.body.sender_number.is_none() {
            message.body.sender_number = match chat.0 {
                RecipientType::Contact => Some(chat.1.clone()),
                RecipientType::Group => match message.body.sender_jid.strip_suffix("@lid") {
                    Some(lid) => number_of(pool, account_id, lid, &mut names).await?,
                    None => None,
                },
            };
        }
        let readable = !readers.recipients(account_id, chat.0, &chat.1).is_empty();
        let kept_for_owner =
            readers.owner(account_id).is_some() && readers.history(account_id).every_chat();
        if !readable && !kept_for_owner {
            continue;
        }
        named_messages.push((chat, message));
    }

    let mut imported = 0_u64;
    let mut remaining = named_messages.into_iter().peekable();
    while remaining.peek().is_some() {
        let batch: Vec<_> = remaining.by_ref().take(BATCH).collect();
        // Already on the phone. `save_many` marks the rows not live, so a wait does not hear them.
        imported += write_batch(pool, readers, account_id, batch).await?;
    }
    Ok(imported)
}

async fn write_batch(
    pool: &PgPool,
    readers: &Readers,
    account_id: Uuid,
    batch: Vec<((RecipientType, String), Imported)>,
) -> anyhow::Result<u64> {
    let mut rows = inbox_messages::NewMessages::default();
    let mut bodies = Vec::with_capacity(batch.len());
    for ((recipient_type, id), message) in batch {
        let record = Body::from(message.body);
        rows.push(&inbox_messages::NewMessage {
            account_id,
            chat_type: recipient_type.as_str(),
            chat_id: &id,
            message_id: &message.message_id,
            from_me: message.from_me,
            sent_at: message.sent_at,
            expires_at: message.expires_at,
        });
        bodies.push((
            recipient_type,
            id,
            message.message_id,
            serde_json::to_vec(&record)?,
        ));
    }
    let inserted: HashSet<_> = inbox_messages::save_many(pool, account_id, &rows)
        .await?
        .into_iter()
        .map(|row| (row.chat_type, row.chat_id, row.message_id))
        .collect();
    let mut count = 0_u64;
    for (recipient_type, id, message_id, plaintext) in bodies {
        if !inserted.contains(&(
            recipient_type.as_str().to_owned(),
            id.clone(),
            message_id.clone(),
        )) {
            continue;
        }
        count += 1;
        for (connection_id, public_key) in readers.recipients(account_id, recipient_type, &id) {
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
        if let Some((user_id, public_key)) = readers.owner(account_id) {
            let sealed = inbox_key::seal(
                &public_key,
                SealRef {
                    account_id,
                    chat_type: recipient_type.as_str(),
                    chat_id: &id,
                    message_id: &message_id,
                    connection_id: user_id,
                    kind: "body",
                    seq: 0,
                },
                &plaintext,
            )?;
            crate::db::owner_seals::insert(
                pool,
                crate::db::owner_seals::NewSeal {
                    account_id,
                    chat_type: recipient_type.as_str(),
                    chat_id: &id,
                    message_id: &message_id,
                    user_id,
                    kind: "body",
                    seq: 0,
                    sealed: &sealed,
                },
            )
            .await?;
        }
    }
    Ok(count)
}

/// The number behind a LID, remembered for the rest of the chunk
async fn number_of(
    pool: &PgPool,
    account_id: Uuid,
    lid: &str,
    names: &mut HashMap<String, Option<String>>,
) -> sqlx::Result<Option<String>> {
    if let Some(number) = names.get(lid) {
        return Ok(number.clone());
    }
    let found = named(pool, account_id, Chat::Lid(lid.to_owned()))
        .await?
        .map(|(_, number)| number);
    names.insert(lid.to_owned(), found.clone());
    Ok(found)
}

#[cfg(test)]
mod tests;
