//! `react_to_message`

use schemars::JsonSchema;
use serde::Deserialize;
use validator::{ValidationError, ValidationErrors};

use super::{
    Caller, OpError, Trace, approval_url, ask, chat_facts, facts,
    inbox::{opened, readable_since, reading_on},
    lock,
    review::{ReactRequest, ReactedMessage, Request},
    sends::{SendOutcome, SendResult},
    tell_owner, whatsapp_ready,
};
use crate::{
    agents::{
        Decision,
        decide::{Action, ChatRef, Facts, decide},
    },
    db::{
        deliveries::{self, NewDelivery},
        inbox_messages,
    },
    scheduler::{RecipientType, draft},
    state::AppState,
    whatsapp::inbox::Kind,
};

/// Characters one reaction may have: the longest emoji, a family joined from four people with
/// skin tones, has 15
const EMOJI_CHARS_MAX: usize = 16;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReactInput {
    /// `contact` for a person, `group` for a WhatsApp group
    pub recipient_type: RecipientType,
    /// For a contact, the phone number with its country code. For a group, its id as `list_chats`
    /// or `find_chats` gives it.
    pub recipient: String,
    /// The message's `id` from `read_messages` or `search_messages`, in this same chat
    pub message_id: String,
    /// One emoji, such as 👍 or ❤️. An empty one takes the owner's reaction back.
    pub emoji: String,
}

/// Adds an error unless `emoji` is empty or looks like one emoji: no letters, digits only in a
/// keycap, no spaces, and short
pub(super) fn check_emoji(emoji: &str, errors: &mut ValidationErrors) {
    let emoji = emoji.trim();
    if emoji.is_empty() {
        return;
    }
    let looks_like_one = emoji.chars().count() <= EMOJI_CHARS_MAX
        && !emoji.is_ascii()
        && !emoji
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c.is_ascii_alphabetic());
    if !looks_like_one {
        let mut error = ValidationError::new("emoji");
        error.message = Some("isn't a single emoji".into());
        errors.add("emoji", error);
    }
}

/// Reacts to a message in a chat this connection may read and send to, or asks the owner first
///
/// # Errors
/// [`OpError::Invalid`] for a bad chat or emoji, [`OpError::NotFound`] for a message that isn't
/// kept or is out of reach, [`OpError::Refused`] when the grant says no,
/// [`OpError::WhatsAppNotReady`] when it would go out but WhatsApp can't send.
pub async fn react_to_message(
    state: &AppState,
    caller: &Caller,
    input: ReactInput,
) -> Result<SendResult, OpError> {
    let mut trace = Trace::new("react_to_message");
    let result = run_react(state, caller, input, &mut trace).await;
    trace.finish(state, caller, &result).await;
    result
}

async fn run_react(
    state: &AppState,
    caller: &Caller,
    input: ReactInput,
    trace: &mut Trace,
) -> Result<SendResult, OpError> {
    reading_on(state, caller)?;
    let mut errors = ValidationErrors::new();
    draft::check_recipient(input.recipient_type, &input.recipient, None, &mut errors);
    check_emoji(&input.emoji, &mut errors);
    draft::finish(errors)?;
    let recipient = input.recipient_type.normalized(&input.recipient);
    let chat = ChatRef {
        recipient_type: input.recipient_type,
        recipient: &recipient,
    };
    // Reading the chat is how its messages are known
    if let Decision::Deny(reason) = decide(&caller.grant, Action::ReadChat(chat), &Facts::default())
    {
        return Err(caller.refused(reason));
    }
    let scope = inbox_messages::Scope {
        user_id: caller.user_id(),
        chat: Some((input.recipient_type.as_str(), &recipient)),
        since: readable_since(state, caller).await?,
    };
    let message = inbox_messages::find(&state.pool, scope, input.message_id.trim())
        .await?
        .ok_or(OpError::NotFound(
            "That message isn't kept in this chat, or is older than this connection may read. \
             Use an id that read_messages gave for the same chat.",
        ))?;
    let body = opened(state, &message)
        .ok_or_else(|| OpError::Internal(anyhow::anyhow!("a kept WhatsApp message didn't open")))?;
    let known = chat_facts(state, caller, chat).await?;
    trace.chat(input.recipient_type, &recipient, known.name.as_deref());
    let emoji = input.emoji.trim().to_owned();

    let mut transaction = state.pool.begin().await?;
    let grant = lock(&mut transaction, caller).await?;
    let facts = facts(&mut transaction, caller, chat, known.saved).await?;
    match decide(&grant, Action::Send(chat), &facts) {
        Decision::Deny(reason) => Err(caller.refused(reason)),
        Decision::Allow | Decision::AllowOwn => {
            whatsapp_ready(state, caller.user_id())?;
            let delivery_id = deliveries::create(
                &mut *transaction,
                NewDelivery {
                    user_id: caller.user_id(),
                    scheduled_message_id: None,
                    connection_id: Some(caller.id()),
                    recipient_type: input.recipient_type,
                    recipient: &recipient,
                    recipient_name: known.name.as_deref(),
                    body: &emoji,
                    reply_to: None,
                    mentions: &[],
                    react_to: Some(&message.message_id),
                },
            )
            .await?;
            transaction.commit().await?;
            Ok(SendResult {
                outcome: SendOutcome::Queued,
                message: "The reaction is queued and goes out shortly. It hasn't been sent yet; \
                          list_deliveries shows when it is.",
                delivery_id: Some(delivery_id),
                approval_id: None,
                approval_url: None,
            })
        }
        Decision::Ask => {
            let request = Request::React(ReactRequest {
                recipient_type: input.recipient_type,
                recipient,
                recipient_name: known.name,
                message_id: message.message_id.clone(),
                emoji,
                message: ReactedMessage {
                    kind: body.kind,
                    text: body.text.or_else(|| {
                        (body.kind == Kind::Document)
                            .then_some(body.file_name)
                            .flatten()
                    }),
                    sent_at: message.sent_at,
                    from_me: message.from_me,
                    sender_name: body.sender_name,
                    sender_number: body.sender_number,
                },
            });
            let approval = ask(&mut transaction, state, caller, &request).await?;
            transaction.commit().await?;
            tell_owner(state, caller, &approval).await;
            trace.asked = true;
            Ok(SendResult {
                outcome: SendOutcome::WaitingForApproval,
                message: "The reaction waits for the owner's approval and hasn't been sent. Give \
                          the owner the approval_url to approve it, and check get_approval to see \
                          whether they have. It expires if nobody answers within 24 hours.",
                delivery_id: None,
                approval_id: Some(approval.id),
                approval_url: Some(approval_url(&state.app_url, approval.id)),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use validator::ValidationErrors;

    use super::check_emoji;

    fn passes(emoji: &str) -> bool {
        let mut errors = ValidationErrors::new();
        check_emoji(emoji, &mut errors);
        errors.is_empty()
    }

    #[test]
    fn one_emoji_passes_and_words_dont() {
        for emoji in ["👍", "❤️", " 😂 ", "👍🏽", "🇧🇩", "1️⃣", "👨‍👩‍👧‍👦", ""]
        {
            assert!(passes(emoji), "{emoji:?} should pass");
        }
        for text in ["ok", ":)", "+1", "nice 👍", "👍 👍", "a👍"] {
            assert!(!passes(text), "{text:?} shouldn't pass");
        }
    }
}
