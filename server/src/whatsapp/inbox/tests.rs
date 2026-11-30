use std::sync::Arc;

use chrono::{TimeDelta, Utc};
use sqlx::PgPool;
use tokio::sync::mpsc;
use uuid::Uuid;
use whatsapp_rust::{
    prelude::{Jid, wa},
    protobuf::MessageField,
    wacore::{
        proto_helpers::MessageBuilderExt,
        types::{events::InboundMessage, message::MessageInfo},
    },
};

use super::{
    Body, Change, Chat, Content, Feed, History, Kind, Reaction, Readers, WINDOW_DAYS, apply,
    content_of, open_body, sweep, terms,
};
use crate::{
    agents::{
        Grant, Preset,
        grant::{self, ChatRule, Scope, SendLevel},
        key::AccessKey,
    },
    crypto::Cipher,
    db::{
        agent_connections::{self, Credential, NewConnection},
        inbox_messages, message_history, whatsapp_accounts, whatsapp_contacts,
    },
    scheduler::RecipientType,
    whatsapp::contacts::{Names, seal_names},
};

const ADA: &str = "8801700000001";
const BOB: &str = "8801700000002";
const GROUP: &str = "120363000000000000@g.us";

/// A grant that reads only the chats listed
fn reading(chats: &[&str]) -> Grant {
    let mut grant = Preset::AskBeforeSending.grant();
    grant.chats.scope = Scope::Selected;
    for id in chats {
        grant.chats.rules.push(ChatRule {
            chat: grant::Chat {
                recipient_type: if id.ends_with("@g.us") {
                    RecipientType::Group
                } else {
                    RecipientType::Contact
                },
                id: (*id).to_owned(),
                name: None,
            },
            read: true,
            send: SendLevel::Ask,
            daily_limit: None,
            note: None,
        });
    }
    grant
}

fn readers(account_id: Uuid, grants: Vec<Grant>) -> Readers {
    let readers = Readers::default();
    readers.0.write().unwrap().grants.insert(account_id, grants);
    readers
}

fn feed(account_id: Uuid, readers: Readers) -> Feed {
    Feed {
        account_id,
        readers,
        changes: mpsc::unbounded_channel().0,
    }
}

fn inbound(info: MessageInfo, message: wa::Message) -> InboundMessage {
    InboundMessage::builder()
        .message(Arc::new(message))
        .info(Arc::new(info))
        .build()
}

fn direct(from: &str, id: &str, message: wa::Message) -> InboundMessage {
    let mut info = MessageInfo::default();
    info.source.chat = Jid::pn(from);
    info.source.sender = Jid::pn(from);
    info.id = id.into();
    info.push_name = "Ada L.".into();
    info.timestamp = whatsapp_rust::Timestamp::from_millis(Utc::now().timestamp_millis()).unwrap();
    inbound(info, message)
}

fn protocol(
    kind: wa::message::protocol_message::Type,
    target: &str,
    edited: Option<wa::Message>,
) -> wa::Message {
    let mut key = wa::MessageKey::default();
    key.id = Some(target.to_owned());
    let mut protocol = wa::message::ProtocolMessage::default();
    protocol.r#type = Some(kind);
    protocol.key = MessageField::some(key);
    if let Some(edited) = edited {
        protocol.edited_message = MessageField::some(edited);
    }
    let mut message = wa::Message::default();
    message.protocol_message = MessageField::some(protocol);
    message
}

fn reacting(target: &str, emoji: &str) -> wa::Message {
    let mut key = wa::MessageKey::default();
    key.id = Some(target.to_owned());
    let mut reaction = wa::message::ReactionMessage::default();
    reaction.key = MessageField::some(key);
    reaction.text = Some(emoji.to_owned());
    let mut message = wa::Message::default();
    message.reaction_message = MessageField::some(reaction);
    message
}

fn someone(jid: &str, emoji: &str) -> Reaction {
    Reaction {
        sender_jid: jid.to_owned(),
        sender_number: None,
        from_me: false,
        emoji: emoji.to_owned(),
    }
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
    (user_id, account.id)
}

fn arrived(chat: Chat, id: &str, text: &str) -> Change {
    Change::Arrived {
        chat,
        message_id: id.to_owned(),
        from_me: false,
        sent_at: Utc::now(),
        expires_at: None,
        body: Body {
            sender_jid: format!("{ADA}@s.whatsapp.net"),
            sender_number: Some(ADA.to_owned()),
            sender_name: None,
            kind: Kind::Text,
            text: Some(text.to_owned()),
            file_name: None,
            reply_to: None,
            mentions: Vec::new(),
            edited: false,
            media: None,
            reactions: Vec::new(),
        },
    }
}

fn scope<'a>(user_id: Uuid, kind: &'a str, chat: &'a str) -> inbox_messages::Scope<'a> {
    inbox_messages::Scope {
        user_id,
        chat: Some((kind, chat)),
        since: None,
    }
}

async fn kept(pool: &PgPool, user_id: Uuid, number: &str) -> Vec<inbox_messages::Kept> {
    inbox_messages::page(pool, scope(user_id, "contact", number), None, 50)
        .await
        .unwrap()
}

#[test]
fn only_a_readable_chat_is_captured() {
    let account_id = Uuid::new_v4();
    let feed = feed(account_id, readers(account_id, vec![reading(&[ADA])]));

    let captured = feed.captured(&direct(ADA, "A1", wa::Message::text("Hello")));
    let Some(Change::Arrived {
        chat,
        message_id,
        from_me,
        body,
        ..
    }) = captured
    else {
        panic!("{captured:?}");
    };
    assert_eq!(chat, Chat::Number(ADA.to_owned()));
    assert_eq!(message_id, "A1");
    assert!(!from_me);
    assert_eq!(body.text.as_deref(), Some("Hello"));
    assert_eq!(body.sender_number.as_deref(), Some(ADA));
    assert_eq!(body.sender_name.as_deref(), Some("Ada L."));
    assert_eq!(body.sender_jid, format!("{ADA}@s.whatsapp.net"));

    assert_eq!(
        feed.captured(&direct(BOB, "B1", wa::Message::text("Hi"))),
        None
    );
    // Another account's readers don't count
    let other = self::feed(Uuid::new_v4(), feed.readers);
    assert_eq!(
        other.captured(&direct(ADA, "A2", wa::Message::text("Hi"))),
        None
    );
}

#[test]
fn a_group_and_a_chat_addressed_by_lid_are_named_as_a_grant_names_them() {
    let account_id = Uuid::new_v4();
    let feed = feed(
        account_id,
        readers(account_id, vec![reading(&[ADA, GROUP])]),
    );

    let mut info = MessageInfo::default();
    info.source.chat = GROUP.parse().unwrap();
    info.source.sender = Jid::lid("99887766");
    info.source.sender_alt = Some(Jid::pn(BOB));
    info.source.is_group = true;
    info.id = "G1".into();
    let in_group = inbound(info, wa::Message::text("Meeting at 5"));
    let Some(Change::Arrived { chat, body, .. }) = feed.captured(&in_group) else {
        panic!("not captured");
    };
    assert_eq!(chat, Chat::Group(GROUP.to_owned()));
    assert_eq!(body.sender_number.as_deref(), Some(BOB));
    assert_eq!(body.sender_jid, "99887766@lid");

    // The owner's own message from the phone, in a chat WhatsApp addresses by LID
    let mut info = MessageInfo::default();
    info.source.chat = Jid::lid("11223344");
    info.source.sender = Jid::lid("55555555");
    info.source.is_from_me = true;
    info.source.recipient_alt = Some(Jid::pn(ADA));
    info.id = "M1".into();
    info.push_name = "Me".into();
    let mine = inbound(info.clone(), wa::Message::text("On my way"));
    let Some(Change::Arrived {
        chat,
        from_me,
        body,
        ..
    }) = feed.captured(&mine)
    else {
        panic!("not captured");
    };
    assert_eq!(chat, Chat::Number(ADA.to_owned()));
    assert!(from_me);
    assert_eq!((body.sender_number, body.sender_name), (None, None));

    // Without the number, the writer looks it up
    info.source.recipient_alt = None;
    let unnamed = inbound(info, wa::Message::text("On my way"));
    assert!(matches!(
        feed.captured(&unnamed),
        Some(Change::Arrived { chat: Chat::Lid(lid), .. }) if lid == "11223344"
    ));
}

#[test]
fn statuses_and_channels_are_not_chats() {
    let account_id = Uuid::new_v4();
    let mut everything = Preset::AskBeforeSending.grant();
    everything.chats.default.read = true;
    let feed = feed(account_id, readers(account_id, vec![everything]));
    for chat in ["status@broadcast", "120363111111111111@newsletter"] {
        let mut info = MessageInfo::default();
        info.source.chat = chat.parse().unwrap();
        info.source.sender = Jid::pn(ADA);
        info.id = "S1".into();
        let message = inbound(info, wa::Message::text("Hello"));
        assert_eq!(feed.captured(&message), None, "{chat}");
    }
    // Under "all chats" with reading on, any person's chat is captured
    assert!(
        feed.captured(&direct(BOB, "B1", wa::Message::text("Hi")))
            .is_some()
    );
}

#[test]
fn reads_what_a_message_holds() {
    use wa::message::protocol_message::Type;

    let text = |text: &str, reply_to: Option<&str>| Content::Message {
        kind: Kind::Text,
        text: Some(text.to_owned()),
        file_name: None,
        reply_to: reply_to.map(str::to_owned),
        mentions: Vec::new(),
        media: None,
    };
    assert_eq!(
        content_of(&wa::Message::text("  Hello  ")),
        text("Hello", None)
    );

    let mut context = wa::ContextInfo::default();
    context.stanza_id = Some("Q1".to_owned());
    assert_eq!(
        content_of(&wa::Message::text_with_context("Yes", context)),
        text("Yes", Some("Q1"))
    );

    let mut context = wa::ContextInfo::default();
    context.mentioned_jid = vec!["111@lid".to_owned(), format!("{BOB}@s.whatsapp.net")];
    assert_eq!(
        content_of(&wa::Message::text_with_context(
            "@111 and @bob, look",
            context
        )),
        Content::Message {
            kind: Kind::Text,
            text: Some("@111 and @bob, look".to_owned()),
            file_name: None,
            reply_to: None,
            mentions: vec!["111@lid".to_owned(), format!("{BOB}@s.whatsapp.net")],
            media: None,
        }
    );

    let mut image = wa::message::ImageMessage::default();
    image.caption = Some("The receipt".to_owned());
    let mut picture = wa::Message::default();
    picture.image_message = MessageField::some(image.clone());
    assert_eq!(
        content_of(&picture),
        Content::Message {
            kind: Kind::Image,
            text: Some("The receipt".to_owned()),
            file_name: None,
            reply_to: None,
            mentions: Vec::new(),
            media: None,
        }
    );

    // A captioned picture that answers a message and tags someone carries both on the picture
    let mut answering = image.clone();
    let mut context = wa::ContextInfo::default();
    context.stanza_id = Some("Q2".to_owned());
    context.mentioned_jid = vec!["111@lid".to_owned()];
    answering.context_info = MessageField::some(context);
    let mut reply = wa::Message::default();
    reply.image_message = MessageField::some(answering);
    assert!(matches!(
        content_of(&reply),
        Content::Message { reply_to: Some(id), mentions, .. } if id == "Q2" && mentions == ["111@lid"]
    ));

    let mut document = wa::message::DocumentMessage::default();
    document.file_name = Some("invoice.pdf".to_owned());
    let mut file = wa::Message::default();
    file.document_message = MessageField::some(document);
    assert!(matches!(
        content_of(&file),
        Content::Message { kind: Kind::Document, file_name: Some(name), .. } if name == "invoice.pdf"
    ));

    // View-once pictures are never kept
    image.view_once = Some(true);
    let mut once = wa::Message::default();
    once.image_message = MessageField::some(image);
    assert_eq!(content_of(&once), Content::Nothing);

    assert_eq!(content_of(&wa::Message::default()), Content::Nothing);

    assert_eq!(
        content_of(&protocol(Type::REVOKE, "A1", None)),
        Content::Revoke {
            message_id: "A1".to_owned()
        }
    );
    let edit = protocol(
        Type::MESSAGE_EDIT,
        "A1",
        Some(wa::Message::text("Hello there")),
    );
    assert_eq!(
        content_of(&edit),
        Content::Edit {
            message_id: "A1".to_owned(),
            text: Some("Hello there".to_owned()),
            mentions: Vec::new(),
        }
    );
}

#[test]
fn a_disappearing_message_carries_its_end() {
    let account_id = Uuid::new_v4();
    let feed = feed(account_id, readers(account_id, vec![reading(&[ADA])]));
    let mut message = direct(ADA, "A1", wa::Message::text("Hello"));
    message.ephemeral_expiration = Some(3600);
    let Some(Change::Arrived {
        sent_at,
        expires_at,
        ..
    }) = feed.captured(&message)
    else {
        panic!("not captured");
    };
    assert_eq!(expires_at, Some(sent_at + TimeDelta::hours(1)));
}

#[sqlx::test]
async fn keeps_edits_and_removes_what_arrives(pool: PgPool) {
    let cipher = Cipher::new(&[0; 32]);
    let (user_id, account_id) = account(&pool).await;
    let readers = readers(account_id, vec![reading(&[ADA])]);
    let ada = || Chat::Number(ADA.to_owned());
    let run = async |change| {
        apply(&pool, &cipher, &readers, account_id, change)
            .await
            .unwrap();
    };

    run(arrived(ada(), "A1", "Hello")).await;
    run(arrived(ada(), "A2", "Are you there?")).await;
    // Delivered twice, kept once; another chat's message isn't written at all
    run(arrived(ada(), "A1", "Hello")).await;
    run(arrived(Chat::Number(BOB.to_owned()), "B1", "Hi")).await;
    assert_eq!(kept(&pool, user_id, ADA).await.len(), 2);
    assert!(kept(&pool, user_id, BOB).await.is_empty());

    run(Change::Edited {
        chat: ada(),
        message_id: "A1".to_owned(),
        text: Some("Hello Habib".to_owned()),
        mentions: Vec::new(),
    })
    .await;
    let first = inbox_messages::find(&pool, scope(user_id, "contact", ADA), "A1")
        .await
        .unwrap()
        .unwrap();
    let body = open_body(&cipher, &first).unwrap();
    assert_eq!(body.text.as_deref(), Some("Hello Habib"));
    assert!(body.edited);
    // The text is sealed: the stored bytes don't hold it
    assert!(!first.body.windows(5).any(|window| window == b"Hello"));

    run(Change::Removed {
        chat: ada(),
        message_id: "A2".to_owned(),
    })
    .await;
    assert_eq!(kept(&pool, user_id, ADA).await.len(), 1);

    run(Change::ChatRemoved { chat: ada() }).await;
    assert!(kept(&pool, user_id, ADA).await.is_empty());
}

#[sqlx::test]
async fn a_chat_known_only_by_its_lid_is_found_in_the_address_book(pool: PgPool) {
    let cipher = Cipher::new(&[0; 32]);
    let (user_id, account_id) = account(&pool).await;
    let readers = readers(account_id, vec![reading(&[ADA])]);
    let lid = || Chat::Lid("11223344".to_owned());

    apply(
        &pool,
        &cipher,
        &readers,
        account_id,
        arrived(lid(), "A1", "Hello"),
    )
    .await
    .unwrap();
    assert!(kept(&pool, user_id, ADA).await.is_empty());

    let jid = "11223344@lid";
    let names = Names {
        full_name: Some("Ada".to_owned()),
        first_name: None,
        username: None,
    };
    let sealed = seal_names(&cipher, account_id, jid, &names).unwrap();
    whatsapp_contacts::save(&pool, account_id, jid, Some(ADA), Some("11223344"), &sealed)
        .await
        .unwrap();
    apply(
        &pool,
        &cipher,
        &readers,
        account_id,
        arrived(lid(), "A1", "Hello"),
    )
    .await
    .unwrap();
    assert_eq!(kept(&pool, user_id, ADA).await.len(), 1);
}

#[sqlx::test]
async fn the_sweep_drops_old_messages_and_chats_nobody_reads(pool: PgPool) {
    let cipher = Cipher::new(&[0; 32]);
    let (user_id, account_id) = account(&pool).await;
    let both = readers(account_id, vec![reading(&[ADA, BOB])]);

    for (number, id) in [(ADA, "A1"), (ADA, "A2"), (ADA, "A3"), (BOB, "B1")] {
        let chat = Chat::Number(number.to_owned());
        apply(
            &pool,
            &cipher,
            &both,
            account_id,
            arrived(chat, id, "Hello"),
        )
        .await
        .unwrap();
    }
    sqlx::query!(
        "UPDATE inbox_messages SET sent_at = now() - make_interval(days => $1 + 1)
         WHERE message_id = 'A1'",
        WINDOW_DAYS,
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query!(
        "UPDATE inbox_messages SET expires_at = now() - interval '1 minute'
         WHERE message_id = 'A2'"
    )
    .execute(&pool)
    .await
    .unwrap();

    // Bob's chat is no longer readable by any connection
    let only_ada = readers(account_id, vec![reading(&[ADA])]);
    sweep(&pool, &only_ada).await.unwrap();
    let left = kept(&pool, user_id, ADA).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].message_id, "A3");
    assert!(kept(&pool, user_id, BOB).await.is_empty());
}

#[sqlx::test]
async fn an_owner_keeping_history_keeps_every_chat_for_as_long_as_chosen(pool: PgPool) {
    let cipher = Cipher::new(&[0; 32]);
    let (user_id, account_id) = account(&pool).await;
    // No connection reads anything
    let readers = Readers::default();
    readers.set_history(account_id, History::Days(30));
    assert!(readers.keeps(account_id, RecipientType::Contact, BOB));
    assert!(readers.keeps(account_id, RecipientType::Group, GROUP));
    assert!(!readers.keeps(Uuid::new_v4(), RecipientType::Contact, BOB));

    for id in ["B1", "B2", "B3"] {
        apply(
            &pool,
            &cipher,
            &readers,
            account_id,
            arrived(Chat::Number(BOB.to_owned()), id, "Hello"),
        )
        .await
        .unwrap();
    }
    for (id, days) in [("B1", 10), ("B2", 40)] {
        sqlx::query!(
            "UPDATE inbox_messages SET sent_at = now() - make_interval(days => $1)
             WHERE message_id = $2",
            days,
            id,
        )
        .execute(&pool)
        .await
        .unwrap();
    }
    message_history::save(&pool, user_id, Some(30))
        .await
        .unwrap();
    sweep(&pool, &readers).await.unwrap();
    let left: Vec<_> = kept(&pool, user_id, BOB)
        .await
        .into_iter()
        .map(|message| message.message_id)
        .collect();
    assert_eq!(left, ["B3", "B1"]);

    // Keeping everything keeps what 30 days would drop
    message_history::save(&pool, user_id, None).await.unwrap();
    sqlx::query!("UPDATE inbox_messages SET sent_at = now() - interval '400 days'")
        .execute(&pool)
        .await
        .unwrap();
    sweep(&pool, &readers).await.unwrap();
    assert_eq!(kept(&pool, user_id, BOB).await.len(), 2);

    // Turned off, the chat nobody reads goes
    message_history::delete(&pool, user_id).await.unwrap();
    readers.set_history(account_id, History::Off);
    sweep(&pool, &readers).await.unwrap();
    assert!(kept(&pool, user_id, BOB).await.is_empty());
}

#[sqlx::test]
async fn readers_learn_who_keeps_history(pool: PgPool) {
    let (user_id, account_id) = account(&pool).await;
    message_history::save(&pool, user_id, Some(90))
        .await
        .unwrap();
    let readers = Readers::default();
    readers.reload(&pool).await.unwrap();
    assert_eq!(readers.history(account_id), History::Days(90));
    assert!(readers.keeps(account_id, RecipientType::Contact, ADA));

    message_history::delete(&pool, user_id).await.unwrap();
    readers.reload(&pool).await.unwrap();
    assert_eq!(readers.history(account_id), History::Off);
    assert!(!readers.keeps(account_id, RecipientType::Contact, ADA));
}

#[sqlx::test]
async fn an_edit_gives_the_message_new_terms(pool: PgPool) {
    let cipher = Cipher::new(&[0; 32]);
    let (user_id, account_id) = account(&pool).await;
    let readers = readers(account_id, vec![reading(&[ADA])]);
    let run = async |change| {
        apply(&pool, &cipher, &readers, account_id, change)
            .await
            .unwrap();
    };
    let ada = || Chat::Number(ADA.to_owned());
    run(arrived(ada(), "A1", "Meet at noon")).await;
    run(Change::Edited {
        chat: ada(),
        message_id: "A1".to_owned(),
        text: Some("Meet at five".to_owned()),
        mentions: Vec::new(),
    })
    .await;
    let matching = async |query: &str| {
        let query = terms::of_query(&cipher, account_id, query).unwrap();
        inbox_messages::matching(&pool, scope(user_id, "contact", ADA), &query, None, 10)
            .await
            .unwrap()
            .len()
    };
    assert_eq!(matching("five").await, 1);
    assert_eq!(matching("noon").await, 0);
}

#[sqlx::test]
async fn readers_come_from_the_connections_that_read(pool: PgPool) {
    let (user_id, account_id) = account(&pool).await;
    let create = async |name: &str, grant: &Grant, expired: bool| {
        let key = AccessKey::generate().unwrap();
        agent_connections::create(
            &pool,
            NewConnection {
                user_id,
                name,
                credential: Credential::Key {
                    hash: &key.hash,
                    hint: &key.hint,
                },
                grant,
                expires_at: expired.then(|| Utc::now() - TimeDelta::minutes(1)),
            },
        )
        .await
        .unwrap()
        .unwrap();
    };
    create("Sends only", &Preset::AskBeforeSending.grant(), false).await;
    create("Reads Ada", &reading(&[ADA]), false).await;
    create("Expired", &reading(&[BOB]), true).await;

    let readers = Readers::default();
    readers.reload(&pool).await.unwrap();
    assert!(readers.keeps(account_id, RecipientType::Contact, ADA));
    assert!(!readers.keeps(account_id, RecipientType::Contact, BOB));
    assert!(!readers.keeps(account_id, RecipientType::Group, GROUP));
    assert!(!readers.keeps(Uuid::new_v4(), RecipientType::Contact, ADA));
}

#[test]
fn a_reply_quotes_the_kept_message() {
    use crate::whatsapp::supervisor::{Quote, text_message};

    let chat = Jid::pn(ADA);
    let quote = Quote {
        message_id: "A1".to_owned(),
        sender_jid: "99887766@lid".to_owned(),
        text: Some("Can we meet at 5?".to_owned()),
    };
    let reply = text_message(
        &chat,
        "Yes, see you then".to_owned(),
        Some(quote),
        Vec::new(),
    );
    let text = reply.extended_text_message.as_option().unwrap();
    assert_eq!(text.text.as_deref(), Some("Yes, see you then"));
    let context = text.context_info.as_option().unwrap();
    assert_eq!(context.stanza_id.as_deref(), Some("A1"));
    assert_eq!(context.participant.as_deref(), Some("99887766@lid"));
    assert_eq!(context.remote_jid, None);
    let quoted = context.quoted_message.as_option().unwrap();
    assert_eq!(quoted.conversation.as_deref(), Some("Can we meet at 5?"));

    let plain = text_message(&chat, "Hello".to_owned(), None, Vec::new());
    assert_eq!(plain.conversation.as_deref(), Some("Hello"));
    // A sender that can't be addressed leaves an ordinary message rather than a failed send
    let unaddressed = Quote {
        message_id: "A1".to_owned(),
        sender_jid: String::new(),
        text: None,
    };
    let fallback = text_message(&chat, "Hello".to_owned(), Some(unaddressed), Vec::new());
    assert_eq!(fallback.conversation.as_deref(), Some("Hello"));
}

#[test]
fn a_tag_goes_in_the_message_s_mentions() {
    use crate::whatsapp::supervisor::{Quote, text_message};

    let group: Jid = GROUP.parse().unwrap();
    let tagging = text_message(
        &group,
        "@111 can you check?".to_owned(),
        None,
        vec!["111@lid".to_owned()],
    );
    let text = tagging.extended_text_message.as_option().unwrap();
    assert_eq!(text.text.as_deref(), Some("@111 can you check?"));
    let context = text.context_info.as_option().unwrap();
    assert_eq!(context.mentioned_jid, ["111@lid"]);
    assert_eq!(context.stanza_id, None);

    // Answering someone else's message and tagging them
    let quote = Quote {
        message_id: "G1".to_owned(),
        sender_jid: "111@lid".to_owned(),
        text: Some("Who has the file?".to_owned()),
    };
    let answer = text_message(
        &group,
        "@111 I do".to_owned(),
        Some(quote),
        vec!["111@lid".to_owned()],
    );
    let context = answer
        .extended_text_message
        .as_option()
        .and_then(|text| text.context_info.as_option())
        .unwrap();
    assert_eq!(context.stanza_id.as_deref(), Some("G1"));
    assert_eq!(context.participant.as_deref(), Some("111@lid"));
    assert_eq!(context.mentioned_jid, ["111@lid"]);
}

#[sqlx::test]
async fn what_this_device_sends_is_handed_over_as_the_owners_message(pool: PgPool) {
    let (changes, mut incoming) = mpsc::unbounded_channel();
    let inbox = super::Inbox {
        pool,
        cipher: Cipher::new(&[0; 32]),
        readers: Readers::default(),
        changes,
        imports: Arc::default(),
    };
    let account_id = Uuid::new_v4();
    inbox.sent(
        account_id,
        &Jid::pn(ADA),
        "S1",
        Body::sent(
            "8801700000000@s.whatsapp.net".to_owned(),
            "Yes, see you then".to_owned(),
            Some("A1".to_owned()),
            vec!["111@lid".to_owned()],
        ),
    );
    let (account, change) = incoming.try_recv().unwrap();
    assert_eq!(account, account_id);
    let Change::Arrived {
        chat,
        message_id,
        from_me,
        body,
        ..
    } = change
    else {
        panic!("{change:?}");
    };
    assert_eq!(chat, Chat::Number(ADA.to_owned()));
    assert_eq!(message_id, "S1");
    assert!(from_me);
    assert_eq!(body.text.as_deref(), Some("Yes, see you then"));
    assert_eq!(body.reply_to.as_deref(), Some("A1"));
    assert_eq!(body.mentions, ["111@lid"]);

    // A status update isn't a chat
    inbox.sent(
        account_id,
        &"status@broadcast".parse().unwrap(),
        "S2",
        Body::sent(String::new(), "Hello".to_owned(), None, Vec::new()),
    );
    assert!(incoming.try_recv().is_err());
}

#[sqlx::test]
async fn a_sender_without_a_number_gets_one_from_the_chat_or_the_address_book(pool: PgPool) {
    let cipher = Cipher::new(&[0; 32]);
    let (user_id, account_id) = account(&pool).await;
    let readers = readers(account_id, vec![reading(&[ADA, GROUP])]);
    let unnumbered = |chat: Chat, id: &str| {
        let Change::Arrived {
            chat,
            message_id,
            from_me,
            sent_at,
            expires_at,
            mut body,
        } = arrived(chat, id, "Hello")
        else {
            unreachable!();
        };
        body.sender_jid = "99887766@lid".to_owned();
        body.sender_number = None;
        Change::Arrived {
            chat,
            message_id,
            from_me,
            sent_at,
            expires_at,
            body,
        }
    };
    let number_of = async |kind: &str, chat: &str, id: &str| {
        let kept = inbox_messages::find(&pool, scope(user_id, kind, chat), id)
            .await
            .unwrap()
            .unwrap();
        open_body(&cipher, &kept).unwrap().sender_number
    };
    let run = async |change| {
        apply(&pool, &cipher, &readers, account_id, change)
            .await
            .unwrap();
    };

    run(unnumbered(Chat::Number(ADA.to_owned()), "A1")).await;
    assert_eq!(number_of("contact", ADA, "A1").await.as_deref(), Some(ADA));

    // In a group, only the address book can tell whose LID it is
    run(unnumbered(Chat::Group(GROUP.to_owned()), "G1")).await;
    assert_eq!(number_of("group", GROUP, "G1").await, None);
    let jid = "99887766@lid";
    let names = Names {
        full_name: Some("Bob".to_owned()),
        first_name: None,
        username: None,
    };
    let sealed = seal_names(&cipher, account_id, jid, &names).unwrap();
    whatsapp_contacts::save(&pool, account_id, jid, Some(BOB), Some("99887766"), &sealed)
        .await
        .unwrap();
    run(unnumbered(Chat::Group(GROUP.to_owned()), "G2")).await;
    assert_eq!(number_of("group", GROUP, "G2").await.as_deref(), Some(BOB));
}

#[test]
fn a_reaction_names_the_message_it_is_for() {
    let mut reaction = wa::Message::default();
    reaction.reaction_message = MessageField::some(wa::message::ReactionMessage::default());
    assert_eq!(content_of(&reaction), Content::Nothing);
    assert_eq!(
        content_of(&reacting("A1", "👍")),
        Content::Reaction {
            message_id: "A1".to_owned(),
            emoji: "👍".to_owned(),
        }
    );
}

#[test]
fn each_person_keeps_one_reaction_and_an_empty_one_takes_it_back() {
    let Change::Arrived { mut body, .. } = arrived(Chat::Number(ADA.to_owned()), "A1", "Hi") else {
        unreachable!();
    };
    body.react(someone("111@lid", "👍"));
    body.react(someone("222@lid", "😂"));
    // A new reaction from the same person replaces theirs, and comes first
    body.react(someone("111@lid", "❤️"));
    let mine = Reaction {
        sender_jid: String::new(),
        sender_number: None,
        from_me: true,
        emoji: "🙏".to_owned(),
    };
    body.react(mine.clone());
    let emoji: Vec<&str> = body
        .reactions
        .iter()
        .map(|kept| kept.emoji.as_str())
        .collect();
    assert_eq!(emoji, ["🙏", "❤️", "😂"]);

    body.react(Reaction {
        emoji: String::new(),
        ..mine
    });
    body.react(someone("222@lid", ""));
    assert_eq!(body.reactions, [someone("111@lid", "❤️")]);
}

#[test]
fn a_reaction_in_a_readable_chat_is_captured_with_who_reacted() {
    let account_id = Uuid::new_v4();
    let feed = feed(account_id, readers(account_id, vec![reading(&[ADA])]));
    let Some(Change::Reacted {
        message_id,
        reaction,
        ..
    }) = feed.captured(&direct(ADA, "R1", reacting("A1", "👍")))
    else {
        panic!("not captured");
    };
    assert_eq!(message_id, "A1");
    assert_eq!(reaction.emoji, "👍");
    assert_eq!(reaction.sender_number.as_deref(), Some(ADA));
    assert!(!reaction.from_me);
    assert!(
        feed.captured(&direct(BOB, "R2", reacting("B1", "👍")))
            .is_none()
    );
}

#[sqlx::test]
async fn a_reaction_lands_on_the_message_it_names(pool: PgPool) {
    let cipher = Cipher::new(&[0; 32]);
    let (user_id, account_id) = account(&pool).await;
    let readers = readers(account_id, vec![reading(&[ADA])]);
    let ada = || Chat::Number(ADA.to_owned());
    let run = async |change| {
        apply(&pool, &cipher, &readers, account_id, change)
            .await
            .unwrap();
    };
    let react = |message_id: &str, reaction| Change::Reacted {
        chat: ada(),
        message_id: message_id.to_owned(),
        reaction,
    };

    run(arrived(ada(), "A1", "Lunch at one?")).await;
    run(react("A1", someone(&format!("{ADA}@s.whatsapp.net"), "👍"))).await;
    // A message that isn't kept takes no reaction, and nothing new is kept
    run(react("A9", someone(&format!("{ADA}@s.whatsapp.net"), "👍"))).await;
    assert_eq!(kept(&pool, user_id, ADA).await.len(), 1);

    let first = inbox_messages::find(&pool, scope(user_id, "contact", ADA), "A1")
        .await
        .unwrap()
        .unwrap();
    let body = open_body(&cipher, &first).unwrap();
    assert_eq!(body.text.as_deref(), Some("Lunch at one?"));
    assert_eq!(body.reactions.len(), 1);
    // In a chat with one person, whoever reacted isn't the owner is that person
    assert_eq!(body.reactions[0].sender_number.as_deref(), Some(ADA));
}
