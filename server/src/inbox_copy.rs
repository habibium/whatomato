//! Copies kept messages from the owner seals onto a connection, in the request that unwrapped
//! the owner key. Each batch commits on its own. A dropped request keeps what it finished.

use chrono::Utc;
use uuid::Uuid;

use crate::{
    agents::Grant,
    db::{inbox_seals, message_history, owner_seals},
    inbox_key::{self, InboxKey, SealRef},
    whatsapp::inbox::History,
};

const BATCH: i64 = 100;

/// Seals, to `connection_public`, every kept message `grant` may read that this connection cannot
/// open yet. `since` is the later of the connection's reach and what the owner keeps.
pub async fn copy_grant(
    pool: &sqlx::PgPool,
    owner: &InboxKey,
    user_id: Uuid,
    connection_id: Uuid,
    connection_public: &[u8],
    grant: &Grant,
) -> anyhow::Result<u64> {
    let now = Utc::now();
    let history = History::from_stored(message_history::find(pool, user_id).await?);
    let since = history.since(now).max(grant.chats.reach.since(now));
    let filter = filter_of(grant);
    let mut copied = 0_u64;
    let mut after = None;
    loop {
        let missing = owner_seals::missing_bodies(
            pool,
            owner_seals::MissingQuery {
                user_id,
                connection_id,
                since,
                after_seq: after,
                include_unlisted: filter.include_unlisted,
                allow_types: &filter.allow_types,
                allow_ids: &filter.allow_ids,
                deny_types: &filter.deny_types,
                deny_ids: &filter.deny_ids,
                limit: BATCH,
            },
        )
        .await?;
        if missing.is_empty() {
            break;
        }
        after = missing.last().map(|message| message.seq);
        let ids: Vec<String> = missing
            .iter()
            .map(|message| message.message_id.clone())
            .collect();
        let wanted: std::collections::HashSet<_> = missing
            .iter()
            .map(|message| {
                (
                    message.account_id,
                    message.chat_type.clone(),
                    message.chat_id.clone(),
                    message.message_id.clone(),
                )
            })
            .collect();
        let parts = owner_seals::parts_for(pool, user_id, &ids).await?;
        for part in parts {
            if !wanted.contains(&(
                part.account_id,
                part.chat_type.clone(),
                part.chat_id.clone(),
                part.message_id.clone(),
            )) {
                continue;
            }
            let bound = SealRef {
                account_id: part.account_id,
                chat_type: &part.chat_type,
                chat_id: &part.chat_id,
                message_id: &part.message_id,
                connection_id: user_id,
                kind: &part.kind,
                seq: part.seq,
            };
            let Ok(plain) = owner.open_seal(bound, &part.sealed) else {
                continue;
            };
            let connection_bound = SealRef {
                connection_id,
                ..bound
            };
            let sealed = inbox_key::seal(connection_public, connection_bound, &plain)?;
            inbox_seals::insert_body(
                pool,
                part.account_id,
                &part.chat_type,
                &part.chat_id,
                &part.message_id,
                inbox_seals::NewSeal {
                    connection_id,
                    kind: &part.kind,
                    seq: part.seq,
                    sealed: &sealed,
                },
            )
            .await?;
            if part.kind == "body" {
                copied += 1;
            }
        }
    }
    Ok(copied)
}

struct Filter {
    include_unlisted: bool,
    allow_types: Vec<String>,
    allow_ids: Vec<String>,
    deny_types: Vec<String>,
    deny_ids: Vec<String>,
}

#[cfg(test)]
pub fn grant_reading(chat_id: &str, days: u32) -> Grant {
    use crate::{
        agents::{
            Preset,
            grant::{Chat, ChatRule, Reach, Scope, SendLevel},
        },
        scheduler::RecipientType,
    };

    let mut grant = Preset::AskBeforeSending.grant();
    grant.chats.scope = Scope::Selected;
    grant.chats.reach = Reach::Days(days);
    grant.chats.rules.push(ChatRule {
        chat: Chat {
            recipient_type: RecipientType::Contact,
            id: chat_id.to_owned(),
            name: None,
        },
        read: true,
        send: SendLevel::Ask,
        daily_limit: None,
        note: None,
    });
    grant
}

/// A kept message sealed only to the owner, as capture would once the owner key exists.
#[cfg(test)]
pub async fn keep_owner_message(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    chat_id: &str,
    message_id: &str,
    sent_at: chrono::DateTime<chrono::Utc>,
) -> Uuid {
    use crate::{
        db::{inbox_messages, owner_keys, owner_seals, whatsapp_accounts},
        inbox_key::{self, SealRef},
        whatsapp::inbox::{Body, Kind},
    };

    let account = whatsapp_accounts::find_or_create(pool, user_id)
        .await
        .unwrap();
    let owner = owner_keys::find(pool, user_id).await.unwrap().unwrap();
    inbox_messages::save(
        pool,
        inbox_messages::NewMessage {
            account_id: account.id,
            chat_type: "contact",
            chat_id,
            message_id,
            from_me: false,
            sent_at,
            expires_at: None,
        },
    )
    .await
    .unwrap();
    let plain = serde_json::to_vec(&Body {
        sender_jid: format!("{chat_id}@s.whatsapp.net"),
        sender_number: Some(chat_id.to_owned()),
        sender_name: None,
        kind: Kind::Text,
        text: Some("Hello".to_owned()),
        file_name: None,
        reply_to: None,
        mentions: Vec::new(),
        edited: false,
        media: None,
        reactions: Vec::new(),
    })
    .unwrap();
    let sealed = inbox_key::seal(
        &owner.public_key,
        SealRef {
            account_id: account.id,
            chat_type: "contact",
            chat_id,
            message_id,
            connection_id: user_id,
            kind: "body",
            seq: 0,
        },
        &plain,
    )
    .unwrap();
    owner_seals::insert(
        pool,
        owner_seals::NewSeal {
            account_id: account.id,
            chat_type: "contact",
            chat_id,
            message_id,
            user_id,
            kind: "body",
            seq: 0,
            sealed: &sealed,
        },
    )
    .await
    .unwrap();
    account.id
}

#[cfg(test)]
pub async fn sealed_chats(pool: &sqlx::PgPool, connection_id: Uuid) -> Vec<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT chat_id FROM inbox_seals
         WHERE connection_id = $1 AND kind = 'body'
         ORDER BY chat_id",
    )
    .bind(connection_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

fn filter_of(grant: &Grant) -> Filter {
    let include_unlisted =
        grant.chats.scope == crate::agents::grant::Scope::All && grant.chats.default.read;
    let mut filter = Filter {
        include_unlisted,
        allow_types: Vec::new(),
        allow_ids: Vec::new(),
        deny_types: Vec::new(),
        deny_ids: Vec::new(),
    };
    for rule in &grant.chats.rules {
        let (types, ids) = if rule.read {
            (&mut filter.allow_types, &mut filter.allow_ids)
        } else if include_unlisted {
            (&mut filter.deny_types, &mut filter.deny_ids)
        } else {
            continue;
        };
        types.push(rule.chat.recipient_type.as_str().to_owned());
        ids.push(rule.chat.id.clone());
    }
    filter
}
