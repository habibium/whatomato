use std::io::Write;

use chrono::{DateTime, TimeDelta, Utc};
use flate2::{Compression, write::ZlibEncoder};
use sqlx::PgPool;
use uuid::Uuid;
use whatsapp_rust::{
    HistorySyncAdmission, HistorySyncDecision, HistorySyncMetadata, prelude::wa, waproto,
};

use super::{Admission, import_compressed};
use crate::{
    agents::{Preset, grant::Scope, key::AccessKey},
    db::{
        agent_connections::{self, Credential, NewConnection},
        inbox_messages, inbox_seals, message_history, whatsapp_accounts,
    },
    inbox_key::InboxKey,
    whatsapp::inbox::{History, Readers, open_message},
};

const ADA: &str = "8801700000001";
const BOB: &str = "8801700000002";
const GROUP: &str = "120363000000000000@g.us";
const OWN: &str = "8801700000009";

fn text(body: &str) -> wa::Message {
    let mut message = wa::Message::default();
    message.conversation = Some(body.to_owned());
    message
}

fn protocol(
    kind: wa::message::protocol_message::Type,
    target: &str,
    edited: Option<&str>,
) -> wa::Message {
    let mut key = wa::MessageKey::default();
    key.id = Some(target.to_owned());
    let mut protocol = wa::message::ProtocolMessage::default();
    protocol.key = key.into();
    protocol.r#type = Some(kind);
    if let Some(edited) = edited {
        protocol.edited_message = text(edited).into();
    }
    let mut message = wa::Message::default();
    message.protocol_message = protocol.into();
    message
}

fn entry(
    id: &str,
    from_me: bool,
    participant: Option<&str>,
    sent_at: DateTime<Utc>,
    message: Option<wa::Message>,
) -> wa::HistorySyncMsg {
    let mut key = wa::MessageKey::default();
    key.id = Some(id.to_owned());
    key.from_me = Some(from_me);
    key.participant = participant.map(str::to_owned);
    let mut info = wa::WebMessageInfo::default();
    info.key = key.into();
    info.message_timestamp = u64::try_from(sent_at.timestamp()).ok();
    info.push_name = (!from_me).then(|| "Ada L".to_owned());
    if let Some(message) = message {
        info.message = message.into();
    }
    let mut entry = wa::HistorySyncMsg::default();
    entry.message = info.into();
    entry
}

fn conversation(id: &str, pn: Option<&str>, messages: Vec<wa::HistorySyncMsg>) -> wa::Conversation {
    let mut conversation = wa::Conversation::default();
    conversation.id = id.to_owned();
    conversation.pn_jid = pn.map(str::to_owned);
    conversation.messages = messages;
    conversation
}

fn compressed(conversations: Vec<wa::Conversation>, progress: u32) -> Vec<u8> {
    let mut history = wa::HistorySync::default();
    history.conversations = conversations;
    history.progress = Some(progress);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&waproto::codec::history_sync_to_vec(&history))
        .unwrap();
    encoder.finish().unwrap()
}

/// Ada's chat, a chat WhatsApp names by LID, a group and a status update
fn chunk(now: DateTime<Utc>) -> Vec<u8> {
    use wa::message::protocol_message::Type;

    let ago = |days| now - TimeDelta::days(days);
    compressed(
        vec![
            conversation(
                &format!("{ADA}@s.whatsapp.net"),
                None,
                vec![
                    entry("A1", false, None, ago(3), Some(text("Hello Habib"))),
                    entry("A2", true, None, ago(3), Some(text("Hi Ada"))),
                    entry("A3", false, None, ago(2), Some(text("Wrong chat, sorry"))),
                    entry(
                        "A4",
                        false,
                        None,
                        ago(2),
                        Some(protocol(Type::REVOKE, "A3", None)),
                    ),
                    entry(
                        "A5",
                        true,
                        None,
                        ago(1),
                        Some(protocol(
                            Type::MESSAGE_EDIT,
                            "A2",
                            Some("Hi Ada, how are you?"),
                        )),
                    ),
                    // Older than the owner keeps
                    entry("A6", false, None, ago(400), Some(text("Long ago"))),
                    // A system notice carries no message
                    entry("A7", false, None, ago(1), None),
                ],
            ),
            conversation(
                "111@lid",
                Some(&format!("{BOB}@s.whatsapp.net")),
                vec![entry(
                    "B1",
                    false,
                    None,
                    ago(5),
                    Some(text("Gold price crash")),
                )],
            ),
            conversation(
                GROUP,
                None,
                vec![entry(
                    "G1",
                    false,
                    Some("222@lid"),
                    ago(4),
                    Some(text("Meeting at 5")),
                )],
            ),
            conversation(
                "status@broadcast",
                None,
                vec![entry(
                    "S1",
                    false,
                    Some(&format!("{ADA}@s.whatsapp.net")),
                    ago(1),
                    Some(text("My status")),
                )],
            ),
        ],
        40,
    )
}

#[test]
fn history_is_admitted_only_for_an_owner_who_keeps_it() {
    let readers = Readers::default();
    let account_id = Uuid::new_v4();
    let admission = Admission {
        account_id,
        readers: readers.clone(),
    };
    let metadata = HistorySyncMetadata::default();

    assert_eq!(
        admission.decide(&metadata),
        HistorySyncDecision::RejectAndAcknowledge
    );
    readers.set_history(account_id, History::Days(30));
    assert_eq!(admission.decide(&metadata), HistorySyncDecision::Accept);
    readers.set_history(account_id, History::Off);
    assert_eq!(
        admission.decide(&metadata),
        HistorySyncDecision::RejectAndAcknowledge
    );
}

async fn account(pool: &PgPool) -> (Uuid, Uuid) {
    let user_id = sqlx::query_scalar!(
        "INSERT INTO users (email, password) VALUES ($1, 'unused') RETURNING id",
        format!("{}@example.com", Uuid::new_v4()),
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let account = whatsapp_accounts::find_or_create(pool, user_id)
        .await
        .unwrap();
    sqlx::query!(
        "UPDATE whatsapp_accounts SET phone_number = $1 WHERE id = $2",
        OWN,
        account.id
    )
    .execute(pool)
    .await
    .unwrap();
    (user_id, account.id)
}

async fn reading_all(pool: &PgPool, user_id: Uuid, account_id: Uuid) -> (Readers, InboxKey, Uuid) {
    let mut grant = Preset::AskBeforeSending.grant();
    grant.chats.scope = Scope::All;
    grant.chats.default.read = true;
    let access = AccessKey::generate().unwrap();
    let connection = agent_connections::create(
        pool,
        NewConnection {
            user_id,
            name: "Reader",
            credential: Credential::Key {
                secret: &access.value,
                hash: &access.hash,
                hint: &access.hint,
            },
            grant: &grant,
            expires_at: None,
        },
    )
    .await
    .unwrap()
    .unwrap();
    let key = crate::db::inbox_keys::unlock_access_key(pool, connection.id, &access.value)
        .await
        .unwrap();
    let readers = Readers::default();
    readers.0.write().unwrap().readers.insert(
        account_id,
        vec![super::super::Reader {
            connection_id: connection.id,
            public_key: key.public_key().to_vec(),
            grant,
        }],
    );
    (readers, key, connection.id)
}

#[sqlx::test]
async fn imports_a_held_chunk_once_and_counts_it(pool: PgPool) {
    let (user_id, account_id) = account(&pool).await;
    // The group sender's number, as WhatsApp told the library
    sqlx::query!(
        "INSERT INTO whatsapp_lid_mappings
             (account_id, lid, phone_number, learning_source, created_at, updated_at)
         VALUES ($1, '222', $2, 'test', 0, 0)",
        account_id,
        BOB,
    )
    .execute(&pool)
    .await
    .unwrap();
    message_history::save(&pool, user_id, Some(30))
        .await
        .unwrap();
    let (readers, key, connection_id) = reading_all(&pool, user_id, account_id).await;
    readers.set_history(account_id, History::Days(30));

    import_compressed(&pool, &readers, account_id, chunk(Utc::now()))
        .await
        .unwrap();

    let import = whatsapp_accounts::history_import(&pool, user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(import.progress, Some(40));
    // A6 is older than the 30 days kept
    assert_eq!(import.imported, 4);
    let from_history = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM inbox_messages WHERE account_id = $1 AND NOT live"#,
        account_id,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(from_history, import.imported);

    let scope = inbox_messages::Scope {
        user_id,
        connection_id,
        chat: Some(("group", GROUP)),
        since: None,
    };
    let group = inbox_messages::page(&pool, scope, None, 10).await.unwrap();
    let parts = inbox_seals::parts(
        &pool,
        connection_id,
        &group
            .iter()
            .map(|message| message.chat_type.clone())
            .collect::<Vec<_>>(),
        &group
            .iter()
            .map(|message| message.chat_id.clone())
            .collect::<Vec<_>>(),
        &group
            .iter()
            .map(|message| message.message_id.clone())
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    let body = open_message(&key, connection_id, &group[0], &parts).unwrap();
    assert_eq!(body.sender_number.as_deref(), Some(BOB));

    let everywhere = inbox_messages::Scope {
        user_id,
        connection_id,
        chat: None,
        since: None,
    };
    let found = inbox_messages::page(&pool, everywhere, None, 20)
        .await
        .unwrap();
    let parts = inbox_seals::parts(
        &pool,
        connection_id,
        &found
            .iter()
            .map(|message| message.chat_type.clone())
            .collect::<Vec<_>>(),
        &found
            .iter()
            .map(|message| message.chat_id.clone())
            .collect::<Vec<_>>(),
        &found
            .iter()
            .map(|message| message.message_id.clone())
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    let gold = found.iter().any(|message| {
        open_message(&key, connection_id, message, &parts)
            .ok()
            .and_then(|body| body.text)
            .is_some_and(|text| text.to_lowercase().contains("gold"))
    });
    assert!(gold);

    import_compressed(&pool, &readers, account_id, chunk(Utc::now()))
        .await
        .unwrap();
    let import = whatsapp_accounts::history_import(&pool, user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(import.imported, 4);
}

#[sqlx::test]
async fn history_that_is_off_keeps_nothing(pool: PgPool) {
    let (_user_id, account_id) = account(&pool).await;
    let readers = Readers::default();
    import_compressed(&pool, &readers, account_id, chunk(Utc::now()))
        .await
        .unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM inbox_messages WHERE account_id = $1")
            .bind(account_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}
