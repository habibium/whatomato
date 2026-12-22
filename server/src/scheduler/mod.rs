//! Sends messages. One task, on the server holding the WhatsApp lock: every tick it turns due
//! schedules into deliveries, then starts at most one delivery per account.

pub(crate) mod draft;
pub mod recurrence;
pub mod variables;

use std::{collections::HashMap, future::Future, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::{
    sync::oneshot,
    task::{self, JoinError, JoinHandle, JoinSet},
    time::{MissedTickBehavior, interval, timeout},
};
use utoipa::ToSchema;
use uuid::Uuid;
use whatsapp_rust::prelude::Jid;

use crate::{
    agents::{
        ChatRef,
        firing::{self, Firing},
    },
    crypto::Cipher,
    db::{
        deliveries::{self, Claimed, NewDelivery, WaitingFile},
        outgoing_files, scheduled_messages,
    },
    whatsapp::{
        manager::WhatsApp,
        media::{OutgoingFile, UploadedFile},
        supervisor::{Attached, Recipient, SendFailure},
    },
};

/// Also the pacing, since an account sends at most once a tick: WhatsApp bans accounts that send
/// like a machine
const TICK: Duration = Duration::from_secs(3);
const DUE_PER_TICK: i64 = 100;
/// A send in progress gets this long at shutdown; one cut off counts as interrupted at the next start
const DRAIN_LIMIT: Duration = Duration::from_secs(8);
/// Between tries when nothing went out, about half an hour in all, to outlast a restart or an outage
const RETRY_WAITS: [Duration; 5] = [
    Duration::from_mins(1),
    Duration::from_mins(2),
    Duration::from_mins(4),
    Duration::from_mins(8),
    Duration::from_mins(15),
];
const INTERRUPTED: &str =
    "The server restarted during this send, so it may or may not have gone out";
/// How many files go to WhatsApp at once
const UPLOADS_PER_ACCOUNT: i64 = 2;
const UPLOADS_IN_ALL: usize = 4;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema, sqlx::Type,
)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum RecipientType {
    /// `recipient` holds a phone number's digits
    Contact,
    /// `recipient` holds an `id` from the group list
    Group,
}

impl RecipientType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Contact => "contact",
            Self::Group => "group",
        }
    }

    /// How `recipient` is stored: digits for a contact, without the international prefix `00`;
    /// trimmed for a group. One chat has one stored spelling, which per-chat rules match.
    #[must_use]
    pub fn normalized(self, recipient: &str) -> String {
        match self {
            Self::Contact => {
                let digits: String = recipient.chars().filter(char::is_ascii_digit).collect();
                digits
                    .strip_prefix("00")
                    .map_or_else(|| digits.clone(), str::to_owned)
            }
            Self::Group => recipient.trim().to_owned(),
        }
    }

    /// Why `recipient` can't be a recipient of this type, if so
    #[must_use]
    pub fn problem(self, recipient: &str) -> Option<&'static str> {
        match self {
            Self::Contact => {
                let only_formatting = recipient
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '+' | ' ' | '-' | '(' | ')'));
                let digits = self.normalized(recipient);
                // E.164 allows up to 15 digits, country code included; fewer than 8 can't be a full
                // number, and no country code starts with 0
                if !only_formatting || !(8..=15).contains(&digits.len()) {
                    Some("must be a phone number with its country code")
                } else if digits.starts_with('0') {
                    Some("must start with its country code, not with 0")
                } else {
                    None
                }
            }
            Self::Group => {
                (!is_group_id(recipient.trim())).then_some("must be one of your WhatsApp groups")
            }
        }
    }
}

/// Whether `id` is a group's id as WhatsApp lists it: `<digits>@g.us`, or `<digits>-<digits>@g.us`
/// for an old group. Anything else the library would parse (a device or agent part, another
/// server's spelling) could name the same group a second time, so it's refused.
fn is_group_id(id: &str) -> bool {
    let Some(user) = id.strip_suffix("@g.us") else {
        return false;
    };
    let number = |part: &str| {
        !part.is_empty() && !part.starts_with('0') && part.bytes().all(|b| b.is_ascii_digit())
    };
    let canonical = match user.split_once('-') {
        Some((creator, created)) => number(creator) && number(created),
        None => number(user),
    };
    canonical
        && id
            .parse::<Jid>()
            .is_ok_and(|jid| jid.server.as_str() == "g.us" && jid.user == user)
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema, sqlx::Type,
)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum ScheduleKind {
    /// Goes out at `run_at`
    Once,
    /// Goes out as `recurrence` says, its days read in `timezone`
    Recurring,
}

impl ScheduleKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Recurring => "recurring",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum DeliveryStatus {
    Pending,
    Sending,
    Sent,
    Failed,
}

/// What the scheduler needs from WhatsApp, apart so tests can run without a connection
pub trait Sender: Clone + Send + Sync + 'static {
    /// A file on WhatsApp's servers, ready for a message to carry
    type Uploaded: Send + 'static;

    /// Resolves once this server may send
    fn ready(&self) -> impl Future<Output = ()> + Send;

    fn send(
        &self,
        user_id: Uuid,
        to: Recipient,
        body: String,
        quote: Option<crate::whatsapp::supervisor::Quote>,
        mentions: Vec<String>,
        file: Option<Self::Uploaded>,
    ) -> impl Future<Output = Result<(), SendFailure>> + Send;

    /// Takes `file` to WhatsApp ahead of the message that will carry it
    fn upload(
        &self,
        user_id: Uuid,
        file: OutgoingFile,
    ) -> impl Future<Output = Result<Self::Uploaded, SendFailure>> + Send;

    /// Reacts to `message_id` with `emoji`; an empty one takes the owner's reaction back
    fn react(
        &self,
        user_id: Uuid,
        to: Recipient,
        message_id: String,
        from_me: bool,
        sender_jid: String,
        emoji: String,
    ) -> impl Future<Output = Result<(), SendFailure>> + Send;
}

impl Sender for WhatsApp {
    type Uploaded = UploadedFile;

    async fn ready(&self) {
        self.may_send().await;
    }

    async fn send(
        &self,
        user_id: Uuid,
        to: Recipient,
        body: String,
        quote: Option<crate::whatsapp::supervisor::Quote>,
        mentions: Vec<String>,
        file: Option<UploadedFile>,
    ) -> Result<(), SendFailure> {
        self.send_text(user_id, to, body, quote, mentions, file.map(Attached::from))
            .await
    }

    async fn upload(&self, user_id: Uuid, file: OutgoingFile) -> Result<UploadedFile, SendFailure> {
        self.upload(user_id, file).await
    }

    async fn react(
        &self,
        user_id: Uuid,
        to: Recipient,
        message_id: String,
        from_me: bool,
        sender_jid: String,
        emoji: String,
    ) -> Result<(), SendFailure> {
        self.send_reaction(user_id, to, message_id, from_me, sender_jid, emoji)
            .await
    }
}

/// The running scheduler
pub struct Scheduler {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Scheduler {
    /// `agent_access` is the instance switch: while it's off, agents' schedules are skipped
    #[must_use]
    pub fn spawn(pool: PgPool, cipher: Cipher, sender: impl Sender, agent_access: bool) -> Self {
        let (stop, stopped) = oneshot::channel();
        Self {
            stop,
            task: tokio::spawn(run(pool, cipher, sender, agent_access, stopped)),
        }
    }

    /// Stops starting sends and lets those in progress finish. Comes before WhatsApp's own
    /// shutdown, which would otherwise cut them off.
    pub async fn shutdown(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(
    pool: PgPool,
    cipher: Cipher,
    sender: impl Sender,
    agent_access: bool,
    mut stopped: oneshot::Receiver<()>,
) {
    tokio::select! {
        () = sender.ready() => {}
        _ = &mut stopped => return,
    }
    match deliveries::fail_interrupted(&pool, INTERRUPTED).await {
        Ok(0) => {}
        Ok(failed) => tracing::warn!(failed, "failed deliveries the last server left mid-send"),
        Err(error) => tracing::warn!(?error, "couldn't fail interrupted deliveries"),
    }

    let mut sends = JoinSet::new();
    // By task, so a send that panics can't leave its account busy for good
    let mut busy = HashMap::new();
    let mut uploads = Uploads::new();
    let mut ticks = interval(TICK);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            Some(finished) = sends.join_next_with_id() => {
                let task = finished.map_or_else(|error| error.id(), |(task, ())| task);
                busy.remove(&task);
            }
            Some(finished) = uploads.tasks.join_next_with_id() => {
                uploads.finished(&pool, finished).await;
            }
            _ = ticks.tick() => {
                if let Err(error) = enqueue_due(&pool, &cipher, Utc::now(), agent_access).await {
                    tracing::warn!(?error, "couldn't enqueue due messages");
                }
                uploads.forget_gone(&pool).await;
                if let Err(error) = uploads.start(&pool, &cipher, &sender).await {
                    tracing::warn!(?error, "couldn't start uploads");
                }
                let holding: Vec<Uuid> = busy.values().copied().collect();
                match deliveries::claim(&pool, &holding, &uploads.done()).await {
                    Ok(claimed) => {
                        for delivery in claimed {
                            let user_id = delivery.user_id;
                            let file = uploads.done.remove(&delivery.id);
                            let send = sends.spawn(deliver(
                                pool.clone(),
                                cipher.clone(),
                                sender.clone(),
                                delivery,
                                file,
                            ));
                            busy.insert(send.id(), user_id);
                        }
                    }
                    Err(error) => tracing::warn!(?error, "couldn't claim deliveries"),
                }
            }
        }
    }
    let _ = timeout(DRAIN_LIMIT, sends.join_all()).await;
}

/// Files going to WhatsApp ahead of their messages. An account sends one message at a time and a
/// large file can take minutes, so a message waits here for its file instead of in its turn.
struct Uploads<S: Sender> {
    tasks: JoinSet<Result<S::Uploaded, SendFailure>>,
    /// The message each task's file is for, and its account
    under_way: HashMap<task::Id, (Uuid, Uuid)>,
    done: HashMap<Uuid, S::Uploaded>,
}

impl<S: Sender> Uploads<S> {
    fn new() -> Self {
        Self {
            tasks: JoinSet::new(),
            under_way: HashMap::new(),
            done: HashMap::new(),
        }
    }

    /// The messages whose file is up
    fn done(&self) -> Vec<Uuid> {
        self.done.keys().copied().collect()
    }

    /// Starts on the files of due messages, as far as the limits allow
    async fn start(&mut self, pool: &PgPool, cipher: &Cipher, sender: &S) -> sqlx::Result<()> {
        if self.under_way.len() >= UPLOADS_IN_ALL {
            return Ok(());
        }
        let mut accounts: HashMap<Uuid, i64> = HashMap::new();
        for (_, user_id) in self.under_way.values() {
            *accounts.entry(*user_id).or_default() += 1;
        }
        let known: Vec<Uuid> = self
            .under_way
            .values()
            .map(|(delivery, _)| *delivery)
            .chain(self.done.keys().copied())
            .collect();
        for file in deliveries::waiting_files(pool, &known, UPLOADS_PER_ACCOUNT).await? {
            let account = accounts.entry(file.user_id).or_default();
            if *account >= UPLOADS_PER_ACCOUNT {
                continue;
            }
            if self.under_way.len() >= UPLOADS_IN_ALL {
                break;
            }
            *account += 1;
            let whose = (file.id, file.user_id);
            let task = self
                .tasks
                .spawn(upload(pool.clone(), cipher.clone(), sender.clone(), file));
            self.under_way.insert(task.id(), whose);
        }
        Ok(())
    }

    /// Keeps a file that went up, or counts the try that failed
    async fn finished(
        &mut self,
        pool: &PgPool,
        finished: Result<(task::Id, Result<S::Uploaded, SendFailure>), JoinError>,
    ) {
        let (task, outcome) = finished.unwrap_or_else(|error| {
            tracing::error!(?error, "an upload ended early");
            (error.id(), Err(SendFailure::Failed))
        });
        let Some((id, _)) = self.under_way.remove(&task) else {
            return;
        };
        match outcome {
            Ok(file) => {
                self.done.insert(id, file);
            }
            Err(failure) => {
                tracing::warn!(delivery = %id, ?failure, "a send's file didn't go up");
                match deliveries::count_try(pool, id).await {
                    Ok(Some((attempts, file_id))) => {
                        settle(pool, id, attempts, &Err(failure), file_id).await;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::error!(delivery = %id, ?error, "couldn't count a failed upload");
                    }
                }
            }
        }
    }

    /// Lets go of files whose message is no longer waiting, as when its owner cancelled it
    async fn forget_gone(&mut self, pool: &PgPool) {
        if self.done.is_empty() {
            return;
        }
        match deliveries::still_pending(pool, &self.done()).await {
            Ok(pending) => self.done.retain(|id, _| pending.contains(id)),
            Err(error) => tracing::warn!(?error, "couldn't check uploaded files"),
        }
    }
}

/// Takes a message's file to WhatsApp, read a part at a time
async fn upload<S: Sender>(
    pool: PgPool,
    cipher: Cipher,
    sender: S,
    file: WaitingFile,
) -> Result<S::Uploaded, SendFailure> {
    let unreadable = |error: anyhow::Error| {
        tracing::warn!(delivery = %file.id, "a send's file couldn't be read: {error:#}");
        SendFailure::FileUnreadable
    };
    let stored = outgoing_files::find(&pool, file.file_id, file.user_id)
        .await
        .map_err(|error| unreadable(error.into()))?
        .ok_or(SendFailure::FileGone)?;
    let (kind, mime_type) = (stored.kind, stored.mime_type.clone());
    let file_name = stored.file_name.clone();
    let data = outgoing_files::bytes(&pool, &cipher, file.file_id, stored)
        .map_err(unreadable)?
        .ok_or(SendFailure::FileGone)?;
    let outgoing = OutgoingFile {
        kind,
        mime_type,
        file_name,
        data,
    };
    sender.upload(file.user_id, outgoing).await
}

/// Queues everything due by `now` and moves each schedule on, in one transaction: a crash can't
/// leave a schedule that queued a send and would queue it again. A run of an agent's schedule is
/// decided again first, and one its connection may no longer make is recorded as skipped.
pub(crate) async fn enqueue_due(
    pool: &PgPool,
    cipher: &Cipher,
    now: DateTime<Utc>,
    agent_access: bool,
) -> sqlx::Result<usize> {
    let mut transaction = pool.begin().await?;
    let due = scheduled_messages::lock_due(&mut *transaction, now, DUE_PER_TICK).await?;
    let mut queued = 0;
    for message in &due {
        let firing = match message.connection_id {
            None => Firing::Send {
                connection_id: None,
            },
            Some(connection_id) => {
                let chat = ChatRef {
                    recipient_type: message.recipient_type,
                    recipient: &message.recipient,
                };
                firing::check(
                    &mut transaction,
                    agent_access,
                    message.user_id,
                    connection_id,
                    chat,
                )
                .await?
            }
        };
        let connection_id = match &firing {
            Firing::Later => continue,
            Firing::Send { connection_id } => *connection_id,
            Firing::Skip(_) => message.connection_id,
        };
        let to = variables::To {
            recipient_type: message.recipient_type,
            recipient: &message.recipient,
            recipient_name: message.recipient_name.as_deref(),
        };
        let due = variables::Due {
            at: message.next_run_at.unwrap_or(now),
            timezone: &message.timezone,
            place: message.recurrence.as_ref().and_then(|json| json.place()),
        };
        // Filled in now, so History shows what went out and a retry sends the same text
        let body = variables::fill_in(
            &mut *transaction,
            cipher,
            message.user_id,
            &to,
            &message.body,
            &due,
        )
        .await;
        let delivery = NewDelivery {
            reply_to: None,
            mentions: &[],
            user_id: message.user_id,
            scheduled_message_id: Some(message.id),
            connection_id,
            recipient_type: message.recipient_type,
            recipient: &message.recipient,
            recipient_name: message.recipient_name.as_deref(),
            body: &body,
            react_to: None,
        };
        match &firing {
            Firing::Skip(why) => {
                deliveries::create_skipped(&mut *transaction, delivery, why).await?;
            }
            Firing::Send { .. } | Firing::Later => {
                deliveries::create(&mut *transaction, delivery).await?;
            }
        }
        let next_run_at = message
            .recurrence
            .as_ref()
            .and_then(|recurrence| recurrence.next_after(&message.timezone, now));
        scheduled_messages::advance(&mut *transaction, message.id, next_run_at, now).await?;
        queued += 1;
    }
    transaction.commit().await?;
    Ok(queued)
}

/// Sends one delivery and records how it went
async fn deliver<S: Sender>(
    pool: PgPool,
    cipher: Cipher,
    sender: S,
    delivery: Claimed,
    file: Option<S::Uploaded>,
) {
    let Claimed {
        id,
        user_id,
        connection_id,
        recipient_type,
        recipient,
        body,
        reply_to,
        mentions,
        react_to,
        file_id,
        attempts,
        held_quote,
    } = delivery;
    if file_id.is_some() && file.is_none() {
        let unread = Err(SendFailure::FileUnreadable);
        settle(&pool, id, attempts, &unread, file_id).await;
        return;
    }
    let to = match (recipient_type, connection_id) {
        // An agent's rules name the number as stored, so its send may not reach another spelling
        (RecipientType::Contact, Some(_)) => Recipient::ExactNumber(recipient),
        (RecipientType::Contact, None) => Recipient::Number(recipient),
        (RecipientType::Group, _) => Recipient::Group(recipient),
    };
    let held = held_quote.as_deref().and_then(|sealed| {
        crate::whatsapp::inbox::open_held_quote(&cipher, id, sealed)
            .inspect_err(|error| {
                tracing::warn!(delivery = %id, "a queued quote didn't open: {error:#}");
            })
            .ok()
    });
    let outcome = if let Some(message_id) = react_to {
        match held {
            Some(held) => {
                sender
                    .react(user_id, to, message_id, held.from_me, held.sender_jid, body)
                    .await
            }
            None => Err(SendFailure::TargetGone),
        }
    } else {
        let quote =
            reply_to
                .zip(held)
                .map(|(message_id, held)| crate::whatsapp::supervisor::Quote {
                    message_id,
                    sender_jid: held.sender_jid,
                    text: held.text,
                });
        sender.send(user_id, to, body, quote, mentions, file).await
    };
    if let Err(failure) = &outcome {
        tracing::warn!(delivery = %id, %user_id, ?failure, attempts, "a send failed");
    }
    settle(&pool, id, attempts, &outcome, file_id).await;
}

/// Records how a try went, and lets go of the message's file once no other try follows
async fn settle(
    pool: &PgPool,
    id: Uuid,
    attempts: i32,
    outcome: &Result<(), SendFailure>,
    file_id: Option<Uuid>,
) {
    if let Err(error) = record(pool, id, attempts, outcome).await {
        tracing::error!(delivery = %id, ?error, "couldn't record a send's outcome");
    }
    let over = match outcome {
        Ok(()) => true,
        Err(failure) => retry_wait(failure, attempts).is_none(),
    };
    if let Some(file_id) = file_id.filter(|_| over)
        && let Err(error) = outgoing_files::release(pool, file_id).await
    {
        tracing::warn!(delivery = %id, ?error, "couldn't release a sent file");
    }
}

async fn record(
    pool: &PgPool,
    id: Uuid,
    attempts: i32,
    outcome: &Result<(), SendFailure>,
) -> sqlx::Result<()> {
    match outcome {
        Ok(()) => deliveries::mark_sent(pool, id).await,
        Err(failure) => match retry_wait(failure, attempts) {
            Some(wait) => {
                let at = Utc::now() + TimeDelta::from_std(wait).unwrap_or_default();
                deliveries::retry_at(pool, id, at, &failure.to_string()).await
            }
            None => deliveries::mark_failed(pool, id, &failure.to_string()).await,
        },
    }
}

/// How long to wait after try number `attempts`, unless that was the last
fn retry_wait(failure: &SendFailure, attempts: i32) -> Option<Duration> {
    if !failure.can_retry() {
        return None;
    }
    let tried = usize::try_from(attempts).ok()?;
    RETRY_WAITS.get(tried.checked_sub(1)?).copied()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use chrono::TimeZone;
    use futures_util::StreamExt as _;

    use super::*;
    use crate::{
        agents::{
            Preset,
            grant::{Chat, ChatRule, Scope, SendLevel},
        },
        db::agent_connections,
        whatsapp::media::FileData,
    };

    fn cipher() -> Cipher {
        Cipher::new(&[0; 32])
    }

    #[derive(Clone)]
    struct FakeSender {
        sent: Arc<Mutex<Vec<(Uuid, String)>>>,
        /// Whether each send asked for its number exactly
        exact: Arc<Mutex<Vec<bool>>>,
        /// The file each send carried, by name
        files: Arc<Mutex<Vec<Option<String>>>>,
        /// The bytes each upload read
        uploaded: Arc<Mutex<Vec<Vec<u8>>>>,
        upload_answers: Arc<Mutex<Vec<Result<(), SendFailure>>>>,
        /// The message and emoji of each reaction
        reactions: Arc<Mutex<Vec<(String, String)>>>,
        answers: Arc<Mutex<Vec<Result<(), SendFailure>>>>,
    }

    impl FakeSender {
        fn answering(answers: Vec<Result<(), SendFailure>>) -> Self {
            Self {
                sent: Arc::default(),
                exact: Arc::default(),
                files: Arc::default(),
                uploaded: Arc::default(),
                upload_answers: Arc::default(),
                reactions: Arc::default(),
                answers: Arc::new(Mutex::new(answers)),
            }
        }
    }

    impl Sender for FakeSender {
        /// The file's name
        type Uploaded = String;

        async fn ready(&self) {
            tokio::task::yield_now().await;
        }

        async fn send(
            &self,
            user_id: Uuid,
            to: Recipient,
            _body: String,
            _quote: Option<crate::whatsapp::supervisor::Quote>,
            _mentions: Vec<String>,
            file: Option<String>,
        ) -> Result<(), SendFailure> {
            tokio::task::yield_now().await;
            self.files.lock().unwrap().push(file);
            self.exact
                .lock()
                .unwrap()
                .push(matches!(to, Recipient::ExactNumber(_)));
            let number = match to {
                Recipient::Number(number)
                | Recipient::ExactNumber(number)
                | Recipient::Group(number) => number,
            };
            self.sent.lock().unwrap().push((user_id, number));
            let mut answers = self.answers.lock().unwrap();
            if answers.is_empty() {
                Ok(())
            } else {
                answers.remove(0)
            }
        }

        async fn upload(&self, _user_id: Uuid, file: OutgoingFile) -> Result<String, SendFailure> {
            let mut bytes = Vec::new();
            match file.data {
                FileData::Whole(data) => bytes = data,
                FileData::Parts { mut parts, .. } => {
                    while let Some(part) = parts.next().await {
                        bytes.extend(part.map_err(|_| SendFailure::FileUnreadable)?);
                    }
                }
            }
            self.uploaded.lock().unwrap().push(bytes);
            let answer = self.upload_answers.lock().unwrap().pop();
            answer.unwrap_or(Ok(()))?;
            Ok(file.file_name.unwrap_or_default())
        }

        async fn react(
            &self,
            _user_id: Uuid,
            _to: Recipient,
            message_id: String,
            _from_me: bool,
            _sender_jid: String,
            emoji: String,
        ) -> Result<(), SendFailure> {
            tokio::task::yield_now().await;
            self.reactions.lock().unwrap().push((message_id, emoji));
            Ok(())
        }
    }

    async fn user(pool: &PgPool) -> Uuid {
        sqlx::query_scalar!(
            "INSERT INTO users (email, password) VALUES ($1, 'unused') RETURNING id",
            format!("{}@example.com", Uuid::new_v4()),
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    fn past() -> DateTime<Utc> {
        Utc::now() - TimeDelta::minutes(5)
    }

    async fn once_due(pool: &PgPool, owner: Uuid) -> Uuid {
        sqlx::query_scalar!(
            "INSERT INTO scheduled_messages (user_id, recipient_type, recipient, body, \
             schedule_kind, run_at, timezone, next_run_at) \
             VALUES ($1, 'contact', '15550001', 'hello', 'once', $2, 'UTC', $2) RETURNING id",
            owner,
            past(),
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[sqlx::test]
    async fn variables_are_filled_in_as_the_message_is_queued(pool: PgPool) {
        use chrono::TimeZone;

        use crate::{
            db::whatsapp_accounts,
            whatsapp::contacts::{Names, seal_names},
        };

        let cipher = Cipher::new(&[0; 32]);
        let owner = user(&pool).await;
        let account_id = whatsapp_accounts::find_or_create(&pool, owner)
            .await
            .unwrap()
            .id;
        let jid = "15550001@s.whatsapp.net";
        let names = Names {
            full_name: Some("Amina Rahman".into()),
            first_name: None,
            username: None,
        };
        let sealed = seal_names(&cipher, account_id, jid, &names).unwrap();
        sqlx::query!(
            "INSERT INTO whatsapp_contacts (account_id, jid, phone_number, names) \
             VALUES ($1, $2, '15550001', $3)",
            account_id,
            jid,
            sealed,
        )
        .execute(&pool)
        .await
        .unwrap();
        // 21:05 in London on a Friday
        let due = Utc.with_ymd_and_hms(2026, 11, 27, 21, 5, 0).unwrap();
        for (recipient, body) in [
            ("15550001", "Hi {{first_name}}, see you {{day}} at {{time}}"),
            ("15550002", "Hi {{first_name|there}}, it's {{date}}"),
        ] {
            sqlx::query!(
                "INSERT INTO scheduled_messages (user_id, recipient_type, recipient, body, \
                 schedule_kind, run_at, timezone, next_run_at) \
                 VALUES ($1, 'contact', $2, $3, 'once', $4, 'Europe/London', $4)",
                owner,
                recipient,
                body,
                due,
            )
            .execute(&pool)
            .await
            .unwrap();
        }

        let now = due + TimeDelta::minutes(1);
        assert_eq!(enqueue_due(&pool, &cipher, now, true).await.unwrap(), 2);
        let mut sent = sqlx::query_scalar!("SELECT body FROM deliveries WHERE user_id = $1", owner)
            .fetch_all(&pool)
            .await
            .unwrap();
        sent.sort();
        assert_eq!(
            sent,
            [
                "Hi Amina, see you Friday at 9:05 PM",
                "Hi there, it's 27 November",
            ]
        );
    }

    async fn recurring_due(pool: &PgPool, owner: Uuid, cron: &str) -> Uuid {
        sqlx::query_scalar!(
            "INSERT INTO scheduled_messages (user_id, recipient_type, recipient, body, \
             schedule_kind, recurrence, timezone, next_run_at) \
             VALUES ($1, 'contact', '15550001', 'hello', 'recurring', \
                     jsonb_build_object('type', 'cron', 'expression', $2::text), 'UTC', $3) \
             RETURNING id",
            owner,
            cron,
            past(),
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn queued(pool: &PgPool, owner: Uuid) -> Uuid {
        deliveries::create(
            pool,
            NewDelivery {
                reply_to: None,
                mentions: &[],
                user_id: owner,
                scheduled_message_id: None,
                connection_id: None,
                recipient_type: RecipientType::Contact,
                recipient: "15550001",
                recipient_name: None,
                body: "hello",
                react_to: None,
            },
        )
        .await
        .unwrap()
    }

    struct Row {
        status: String,
        attempts: i32,
        error: Option<String>,
        waits: bool,
    }

    async fn row(pool: &PgPool, id: Uuid) -> Row {
        sqlx::query_as!(
            Row,
            r#"SELECT status, attempts, error, next_attempt_at > now() AS "waits!"
               FROM deliveries WHERE id = $1"#,
            id
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// Claims the one waiting delivery, as though its file were up already
    async fn claim_one(pool: &PgPool) -> Claimed {
        let files = sqlx::query_scalar!("SELECT id FROM deliveries WHERE file_id IS NOT NULL")
            .fetch_all(pool)
            .await
            .unwrap();
        let mut claimed = deliveries::claim(pool, &[], &files).await.unwrap();
        claimed.pop().unwrap()
    }

    /// Sends a claimed delivery whose file, if it has one, went up first
    async fn finish(pool: &PgPool, sender: FakeSender, claimed: Claimed) {
        let file = match claimed.file_id {
            Some(file_id) => {
                let file = WaitingFile {
                    id: claimed.id,
                    user_id: claimed.user_id,
                    file_id,
                };
                let up = upload(pool.clone(), cipher(), sender.clone(), file).await;
                Some(up.unwrap())
            }
            None => None,
        };
        deliver(pool.clone(), cipher(), sender, claimed, file).await;
    }

    /// Runs every upload under way to its end
    async fn all_up(uploads: &mut Uploads<FakeSender>, pool: &PgPool) {
        while let Some(finished) = uploads.tasks.join_next_with_id().await {
            uploads.finished(pool, finished).await;
        }
    }

    #[sqlx::test]
    async fn a_firing_schedule_carries_its_agent_connection(pool: PgPool) {
        let owner = user(&pool).await;
        let connection = agent(&pool, owner, &full_access()).await;
        let by_agent = once_due(&pool, owner).await;
        once_due(&pool, owner).await;
        sqlx::query!(
            "UPDATE scheduled_messages SET connection_id = $1 WHERE id = $2",
            connection,
            by_agent
        )
        .execute(&pool)
        .await
        .unwrap();

        enqueue_due(&pool, &Cipher::new(&[0; 32]), Utc::now(), true)
            .await
            .unwrap();

        let mut rows = sqlx::query!(
            "SELECT scheduled_message_id, connection_id FROM deliveries WHERE user_id = $1",
            owner
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        rows.sort_by_key(|row| row.scheduled_message_id != Some(by_agent));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].connection_id, Some(connection));
        assert_eq!(rows[1].connection_id, None);
    }

    #[sqlx::test]
    async fn a_one_time_message_queues_once_and_switches_off(pool: PgPool) {
        let owner = user(&pool).await;
        let message = once_due(&pool, owner).await;

        assert_eq!(
            enqueue_due(&pool, &Cipher::new(&[0; 32]), Utc::now(), true)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            enqueue_due(&pool, &Cipher::new(&[0; 32]), Utc::now(), true)
                .await
                .unwrap(),
            0
        );

        let row = scheduled_messages::find(&pool, message, owner)
            .await
            .unwrap()
            .unwrap();
        assert!(!row.enabled);
        assert_eq!(row.next_run_at, None);
        assert!(row.last_run_at.is_some());
        assert_eq!(
            deliveries::count(&pool, owner, deliveries::Filter::default())
                .await
                .unwrap(),
            1
        );
    }

    #[sqlx::test]
    async fn a_recurring_message_moves_to_its_next_match(pool: PgPool) {
        let owner = user(&pool).await;
        let message = recurring_due(&pool, owner, "0 9 * * *").await;
        let now = Utc.with_ymd_and_hms(2030, 1, 1, 12, 0, 0).unwrap();

        assert_eq!(
            enqueue_due(&pool, &Cipher::new(&[0; 32]), now, true)
                .await
                .unwrap(),
            1
        );

        let row = scheduled_messages::find(&pool, message, owner)
            .await
            .unwrap()
            .unwrap();
        assert!(row.enabled);
        assert_eq!(
            row.next_run_at,
            Some(Utc.with_ymd_and_hms(2030, 1, 2, 9, 0, 0).unwrap())
        );
    }

    #[sqlx::test]
    async fn a_sun_schedule_moves_to_the_next_days_sunset_and_reads_the_sun(pool: PgPool) {
        let owner = user(&pool).await;
        // Sunset in Dhaka on 8 November, and just after
        let sunset = Utc.with_ymd_and_hms(2026, 11, 8, 11, 16, 0).unwrap();
        let now = sunset + TimeDelta::minutes(1);
        let message = sqlx::query_scalar!(
            "INSERT INTO scheduled_messages (user_id, recipient_type, recipient, body, \
             schedule_kind, recurrence, timezone, next_run_at) \
             VALUES ($1, 'contact', '15550001', 'Maghrib at {{sunset + 10m}}, iftar at {{time}}', \
                     'recurring', \
                     '{\"type\": \"sun\", \"event\": \"sunset\", \"offset_minutes\": 0, \
                       \"days\": \"* * *\", \"place\": null}', 'Asia/Dhaka', $2) \
             RETURNING id",
            owner,
            sunset,
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(
            enqueue_due(&pool, &Cipher::new(&[0; 32]), now, true)
                .await
                .unwrap(),
            1
        );

        let sent = sqlx::query_scalar!("SELECT body FROM deliveries WHERE user_id = $1", owner)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(sent, "Maghrib at 5:26 PM, iftar at 5:16 PM");
        let row = scheduled_messages::find(&pool, message, owner)
            .await
            .unwrap()
            .unwrap();
        let next = row.next_run_at.unwrap();
        assert_eq!(next.date_naive(), now.date_naive().succ_opt().unwrap());
        assert_eq!(next.format("%H").to_string(), "11");
    }

    #[sqlx::test]
    async fn a_schedule_that_can_no_longer_match_switches_off(pool: PgPool) {
        let owner = user(&pool).await;
        let message = recurring_due(&pool, owner, "0 0 31 2 *").await;

        assert_eq!(
            enqueue_due(&pool, &Cipher::new(&[0; 32]), Utc::now(), true)
                .await
                .unwrap(),
            1
        );

        let row = scheduled_messages::find(&pool, message, owner)
            .await
            .unwrap()
            .unwrap();
        assert!(!row.enabled);
    }

    #[sqlx::test]
    async fn a_disabled_message_stays_put(pool: PgPool) {
        let owner = user(&pool).await;
        let message = once_due(&pool, owner).await;
        sqlx::query!(
            "UPDATE scheduled_messages SET enabled = false WHERE id = $1",
            message
        )
        .execute(&pool)
        .await
        .unwrap();

        assert_eq!(
            enqueue_due(&pool, &Cipher::new(&[0; 32]), Utc::now(), true)
                .await
                .unwrap(),
            0
        );
    }

    #[sqlx::test]
    async fn each_account_gets_one_delivery_at_a_time(pool: PgPool) {
        let (first, second) = (user(&pool).await, user(&pool).await);
        queued(&pool, first).await;
        queued(&pool, first).await;
        queued(&pool, second).await;

        let claimed = deliveries::claim(&pool, &[], &[]).await.unwrap();
        assert_eq!(claimed.len(), 2);

        let claimed = deliveries::claim(&pool, &[first], &[]).await.unwrap();
        assert!(claimed.is_empty());

        let claimed = deliveries::claim(&pool, &[], &[]).await.unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].user_id, first);
    }

    /// A queued delivery carrying a held file
    async fn queued_with_file(pool: &PgPool, owner: Uuid) -> (Uuid, Uuid) {
        queued_with_bytes(pool, owner, false).await
    }

    async fn queued_with_bytes(pool: &PgPool, owner: Uuid, whole: bool) -> (Uuid, Uuid) {
        use crate::{
            db::outgoing_files::{self, NewFile},
            whatsapp::media::{FileKind, seal_file},
        };

        let delivery = queued(pool, owner).await;
        let file_id = Uuid::new_v4();
        outgoing_files::save(
            pool,
            NewFile {
                id: file_id,
                user_id: owner,
                connection_id: None,
                kind: FileKind::Document,
                mime_type: "application/pdf",
                file_name: Some("March.pdf"),
                size: 8,
                link: None,
                attached: true,
            },
        )
        .await
        .unwrap();
        if whole {
            let sealed = seal_file(&cipher(), file_id, b"%PDF-1.7").unwrap();
            sqlx::query!(
                "UPDATE outgoing_files SET data = $2, received = 8 WHERE id = $1",
                file_id,
                sealed,
            )
            .execute(pool)
            .await
            .unwrap();
        } else {
            let mut connection = pool.acquire().await.unwrap();
            outgoing_files::save_whole(&mut connection, &cipher(), file_id, b"%PDF-1.7")
                .await
                .unwrap();
        }
        deliveries::attach_file(pool, delivery, file_id)
            .await
            .unwrap();
        (delivery, file_id)
    }

    async fn held(pool: &PgPool, file_id: Uuid) -> bool {
        sqlx::query_scalar!(
            r#"SELECT (data IS NOT NULL OR EXISTS (
                   SELECT 1 FROM outgoing_file_parts p WHERE p.file_id = outgoing_files.id
               )) AS "held!"
               FROM outgoing_files WHERE id = $1"#,
            file_id
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[sqlx::test]
    async fn a_file_goes_with_its_send_and_is_let_go_once_sent(pool: PgPool) {
        let owner = user(&pool).await;
        let (delivery, file_id) = queued_with_file(&pool, owner).await;
        // The first try finds WhatsApp offline, so the file is kept for the next
        let sender = FakeSender::answering(vec![Err(SendFailure::Offline)]);
        finish(&pool, sender.clone(), claim_one(&pool).await).await;
        assert!(held(&pool, file_id).await);
        sqlx::query!(
            "UPDATE deliveries SET next_attempt_at = now() WHERE id = $1",
            delivery
        )
        .execute(&pool)
        .await
        .unwrap();
        finish(&pool, sender.clone(), claim_one(&pool).await).await;

        let files = sender.files.lock().unwrap().clone();
        assert_eq!(files[1].as_deref(), Some("March.pdf"));
        assert_eq!(sender.uploaded.lock().unwrap()[1], b"%PDF-1.7");
        assert!(!held(&pool, file_id).await);
        let status: String =
            sqlx::query_scalar!("SELECT status FROM deliveries WHERE id = $1", delivery)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "sent");
    }

    #[sqlx::test]
    async fn a_send_whose_file_was_let_go_fails_without_sending(pool: PgPool) {
        let owner = user(&pool).await;
        let (delivery, file_id) = queued_with_file(&pool, owner).await;
        outgoing_files::release(&pool, file_id).await.unwrap();
        let sender = FakeSender::answering(Vec::new());
        let mut uploads = Uploads::new();
        uploads.start(&pool, &cipher(), &sender).await.unwrap();
        all_up(&mut uploads, &pool).await;

        assert_eq!(uploads.done().len(), 0);
        let failed = row(&pool, delivery).await;
        assert_eq!(failed.status, "failed");
        assert_eq!(
            failed.error.as_deref(),
            Some("Its picture or file was no longer kept, so it wasn't sent")
        );
        assert!(sender.sent.lock().unwrap().is_empty());
    }

    #[sqlx::test]
    async fn a_good_send_is_marked_sent(pool: PgPool) {
        let owner = user(&pool).await;
        let id = queued(&pool, owner).await;
        let sender = FakeSender::answering(vec![Ok(())]);

        finish(&pool, sender.clone(), claim_one(&pool).await).await;

        assert_eq!(row(&pool, id).await.status, "sent");
        assert_eq!(
            *sender.sent.lock().unwrap(),
            vec![(owner, "15550001".to_owned())]
        );
    }

    #[sqlx::test]
    async fn a_reaction_goes_out_as_one_and_not_as_text(pool: PgPool) {
        let owner = user(&pool).await;
        let id = queued(&pool, owner).await;
        let held = crate::whatsapp::inbox::seal_held_quote(
            &cipher(),
            id,
            &crate::whatsapp::inbox::HeldQuote {
                sender_jid: "15550001@s.whatsapp.net".to_owned(),
                from_me: false,
                text: None,
            },
        )
        .unwrap();
        sqlx::query!(
            "UPDATE deliveries SET react_to = 'A1', body = '👍', held_quote = $2 WHERE id = $1",
            id,
            &held,
        )
        .execute(&pool)
        .await
        .unwrap();
        let sender = FakeSender::answering(Vec::new());

        finish(&pool, sender.clone(), claim_one(&pool).await).await;

        assert_eq!(row(&pool, id).await.status, "sent");
        assert!(sender.sent.lock().unwrap().is_empty());
        assert_eq!(
            *sender.reactions.lock().unwrap(),
            vec![("A1".to_owned(), "👍".to_owned())]
        );
    }

    #[sqlx::test]
    async fn while_offline_a_send_waits_and_tries_again(pool: PgPool) {
        let owner = user(&pool).await;
        let id = queued(&pool, owner).await;
        let sender = FakeSender::answering(vec![Err(SendFailure::Offline)]);

        finish(&pool, sender, claim_one(&pool).await).await;

        let waiting = row(&pool, id).await;
        assert_eq!(waiting.status, "pending");
        assert_eq!(waiting.attempts, 1);
        assert!(waiting.waits);
        assert_eq!(waiting.error.as_deref(), Some("WhatsApp wasn't connected"));
        assert!(deliveries::claim(&pool, &[], &[]).await.unwrap().is_empty());
    }

    #[sqlx::test]
    async fn offline_past_the_last_retry_fails(pool: PgPool) {
        let owner = user(&pool).await;
        let id = queued(&pool, owner).await;
        sqlx::query!("UPDATE deliveries SET attempts = 5 WHERE id = $1", id)
            .execute(&pool)
            .await
            .unwrap();
        let sender = FakeSender::answering(vec![Err(SendFailure::Offline)]);

        finish(&pool, sender, claim_one(&pool).await).await;

        assert_eq!(row(&pool, id).await.status, "failed");
    }

    #[sqlx::test]
    async fn what_may_have_gone_out_is_never_retried(pool: PgPool) {
        let owner = user(&pool).await;
        let id = queued(&pool, owner).await;
        let sender = FakeSender::answering(vec![Err(SendFailure::Unconfirmed)]);

        finish(&pool, sender, claim_one(&pool).await).await;

        assert_eq!(row(&pool, id).await.status, "failed");
    }

    #[sqlx::test]
    async fn a_failure_only_the_user_can_fix_fails_at_once(pool: PgPool) {
        let owner = user(&pool).await;
        let id = queued(&pool, owner).await;
        let sender = FakeSender::answering(vec![Err(SendFailure::NotOnWhatsApp)]);

        finish(&pool, sender, claim_one(&pool).await).await;

        let failed = row(&pool, id).await;
        assert_eq!(failed.status, "failed");
        assert_eq!(
            failed.error.as_deref(),
            Some("This number isn't on WhatsApp")
        );
    }

    #[sqlx::test]
    async fn a_send_cut_off_by_a_crash_fails_instead_of_repeating(pool: PgPool) {
        let owner = user(&pool).await;
        let id = queued(&pool, owner).await;
        claim_one(&pool).await;

        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(run(
            pool.clone(),
            Cipher::new(&[0; 32]),
            FakeSender::answering(vec![]),
            true,
            stopped,
        ));
        tokio::time::sleep(Duration::from_millis(200)).await;
        stop.send(()).unwrap();
        task.await.unwrap();

        let failed = row(&pool, id).await;
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.error.as_deref(), Some(INTERRUPTED));
    }

    #[sqlx::test]
    async fn the_loop_sends_what_comes_due(pool: PgPool) {
        let owner = user(&pool).await;
        once_due(&pool, owner).await;
        let sender = FakeSender::answering(vec![]);

        let scheduler = Scheduler::spawn(pool.clone(), Cipher::new(&[0; 32]), sender.clone(), true);
        tokio::time::sleep(Duration::from_millis(300)).await;
        scheduler.shutdown().await;

        assert_eq!(sender.sent.lock().unwrap().len(), 1);
        let status = sqlx::query_scalar!("SELECT status FROM deliveries WHERE user_id = $1", owner)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "sent");
    }

    fn grant_json(grant: &crate::agents::Grant) -> serde_json::Value {
        serde_json::to_value(grant).unwrap()
    }

    fn full_access() -> serde_json::Value {
        grant_json(&Preset::FullAccess.grant())
    }

    /// Full access, with a rule of its own for 15550001
    fn ruled(send: SendLevel, daily_limit: Option<u32>) -> serde_json::Value {
        let mut grant = Preset::FullAccess.grant();
        grant.chats.rules.push(ChatRule {
            chat: Chat {
                recipient_type: RecipientType::Contact,
                id: "15550001".to_owned(),
                name: None,
            },
            read: false,
            send,
            daily_limit,
            note: None,
        });
        grant_json(&grant)
    }

    async fn agent(pool: &PgPool, owner: Uuid, grant: &serde_json::Value) -> Uuid {
        let key_hash = Uuid::new_v4();
        sqlx::query_scalar!(
            r#"INSERT INTO agent_connections (user_id, name, key_hash, key_hint, "grant")
               VALUES ($1, 'Agent', $2, 'abcd', $3) RETURNING id"#,
            owner,
            key_hash.as_bytes().as_slice(),
            grant,
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn made_by(pool: &PgPool, schedule: Uuid, connection: Uuid) {
        sqlx::query!(
            "UPDATE scheduled_messages SET connection_id = $1 WHERE id = $2",
            connection,
            schedule
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// A user, an agent connection with `grant`, and a one-time message it scheduled, now due
    async fn agents_once(pool: &PgPool, grant: &serde_json::Value) -> (Uuid, Uuid, Uuid) {
        let owner = user(pool).await;
        let connection = agent(pool, owner, grant).await;
        let schedule = once_due(pool, owner).await;
        made_by(pool, schedule, connection).await;
        (owner, connection, schedule)
    }

    #[derive(Debug)]
    struct Fired {
        status: String,
        skipped: bool,
        error: Option<String>,
        connection_id: Option<Uuid>,
    }

    async fn fired(pool: &PgPool, schedule: Uuid) -> Vec<Fired> {
        sqlx::query_as!(
            Fired,
            "SELECT status, skipped, error, connection_id FROM deliveries \
             WHERE scheduled_message_id = $1 ORDER BY created_at, id",
            schedule
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    async fn sent_by(pool: &PgPool, owner: Uuid, connection: Uuid, count: i32) {
        sqlx::query!(
            "INSERT INTO deliveries (user_id, connection_id, recipient_type, recipient, body) \
             SELECT $1, $2, 'contact', '15550001', 'earlier' FROM generate_series(1, $3)",
            owner,
            connection,
            count,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    async fn enqueue(pool: &PgPool, agent_access: bool) -> usize {
        enqueue_due(pool, &Cipher::new(&[0; 32]), Utc::now(), agent_access)
            .await
            .unwrap()
    }

    #[sqlx::test]
    async fn an_agents_schedule_it_may_still_send_fires(pool: PgPool) {
        let (_, connection, schedule) = agents_once(&pool, &full_access()).await;

        assert_eq!(enqueue(&pool, true).await, 1);

        let fired = fired(&pool, schedule).await;
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].status, "pending");
        assert!(!fired[0].skipped);
        assert_eq!(fired[0].error, None);
        assert_eq!(fired[0].connection_id, Some(connection));
    }

    #[sqlx::test]
    async fn a_rule_of_ask_doesnt_ask_again_when_the_schedule_fires(pool: PgPool) {
        let (_, _, schedule) = agents_once(&pool, &ruled(SendLevel::Ask, None)).await;

        enqueue(&pool, true).await;

        let fired = fired(&pool, schedule).await;
        assert_eq!(fired[0].status, "pending");
        assert!(!fired[0].skipped);
    }

    #[derive(Clone, Copy, Debug)]
    enum Stop {
        Paused,
        Expired,
        SwitchOff,
        Unreadable,
        RuleSaysNo,
        OutOfScope,
        ChatLimit,
        Ceiling,
    }

    #[sqlx::test]
    async fn a_run_its_agent_may_no_longer_make_is_skipped_and_says_why(pool: PgPool) {
        let mut selected = Preset::FullAccess.grant();
        selected.chats.scope = Scope::Selected;
        let cases = [
            (
                Stop::Paused,
                full_access(),
                "the agent this schedule belongs to is paused",
            ),
            (
                Stop::Expired,
                full_access(),
                "the agent this schedule belongs to has expired",
            ),
            (
                Stop::SwitchOff,
                full_access(),
                "agent access is switched off",
            ),
            (
                Stop::Unreadable,
                serde_json::json!({ "version": 99 }),
                "couldn't be read",
            ),
            (
                Stop::RuleSaysNo,
                ruled(SendLevel::No, None),
                "no longer allowed to send to this chat",
            ),
            (
                Stop::OutOfScope,
                grant_json(&selected),
                "no longer one of the chats",
            ),
            (
                Stop::ChatLimit,
                ruled(SendLevel::Yes, Some(2)),
                "limit of 2 messages a day to this chat",
            ),
            (Stop::Ceiling, full_access(), "has sent 200 messages"),
        ];
        for (stop, grant, why) in cases {
            let (owner, connection, schedule) = agents_once(&pool, &grant).await;
            match stop {
                Stop::Paused => {
                    agent_connections::pause(&pool, connection, owner)
                        .await
                        .unwrap();
                }
                Stop::Expired => {
                    sqlx::query!(
                        "UPDATE agent_connections SET expires_at = now() - interval '1 minute' \
                         WHERE id = $1",
                        connection
                    )
                    .execute(&pool)
                    .await
                    .unwrap();
                }
                Stop::ChatLimit => sent_by(&pool, owner, connection, 2).await,
                Stop::Ceiling => sent_by(&pool, owner, connection, 200).await,
                Stop::SwitchOff | Stop::Unreadable | Stop::RuleSaysNo | Stop::OutOfScope => {}
            }

            assert_eq!(
                enqueue(&pool, !matches!(stop, Stop::SwitchOff)).await,
                1,
                "{stop:?}"
            );

            let fired = fired(&pool, schedule).await;
            assert_eq!(fired.len(), 1, "{stop:?}");
            assert_eq!(fired[0].status, "failed", "{stop:?}");
            assert!(fired[0].skipped, "{stop:?}");
            assert_eq!(fired[0].connection_id, Some(connection), "{stop:?}");
            let error = fired[0].error.as_deref().unwrap();
            assert!(error.starts_with("Not sent: "), "{stop:?}: {error}");
            assert!(error.contains(why), "{stop:?}: {error}");
            let row = scheduled_messages::find(&pool, schedule, owner)
                .await
                .unwrap()
                .unwrap();
            assert!(!row.enabled, "{stop:?}");
            assert_eq!(row.next_run_at, None, "{stop:?}");
            assert!(row.last_run_at.is_some(), "{stop:?}");
        }
    }

    #[sqlx::test]
    async fn a_skipped_recurring_run_moves_to_its_next_match(pool: PgPool) {
        let owner = user(&pool).await;
        let connection = agent(&pool, owner, &full_access()).await;
        let schedule = recurring_due(&pool, owner, "0 9 * * *").await;
        made_by(&pool, schedule, connection).await;
        agent_connections::pause(&pool, connection, owner)
            .await
            .unwrap();
        let now = Utc.with_ymd_and_hms(2030, 1, 1, 12, 0, 0).unwrap();

        enqueue_due(&pool, &Cipher::new(&[0; 32]), now, true)
            .await
            .unwrap();

        assert!(fired(&pool, schedule).await[0].skipped);
        let row = scheduled_messages::find(&pool, schedule, owner)
            .await
            .unwrap()
            .unwrap();
        assert!(row.enabled);
        assert_eq!(
            row.next_run_at,
            Some(Utc.with_ymd_and_hms(2030, 1, 2, 9, 0, 0).unwrap())
        );
    }

    #[sqlx::test]
    async fn a_streak_of_skips_for_one_reason_is_recorded_once(pool: PgPool) {
        let owner = user(&pool).await;
        let connection = agent(&pool, owner, &full_access()).await;
        let schedule = recurring_due(&pool, owner, "0 * * * *").await;
        made_by(&pool, schedule, connection).await;
        let run = || async {
            sqlx::query!(
                "UPDATE scheduled_messages SET next_run_at = $2 WHERE id = $1",
                schedule,
                past()
            )
            .execute(&pool)
            .await
            .unwrap();
            assert_eq!(enqueue(&pool, true).await, 1, "it moves on each time");
            fired(&pool, schedule)
                .await
                .into_iter()
                .map(|fired| fired.skipped)
                .collect::<Vec<_>>()
        };
        let pool = &pool;
        let expire = |at: Option<DateTime<Utc>>| async move {
            sqlx::query!(
                "UPDATE agent_connections SET expires_at = $2 WHERE id = $1",
                connection,
                at
            )
            .execute(pool)
            .await
            .unwrap();
        };

        agent_connections::pause(pool, connection, owner)
            .await
            .unwrap();
        assert_eq!(run().await, [true]);
        assert_eq!(run().await, [true], "the same reason again");
        assert_eq!(run().await, [true]);

        agent_connections::resume(pool, connection, owner)
            .await
            .unwrap();
        expire(Some(past())).await;
        assert_eq!(run().await, [true, true], "another reason");
        assert_eq!(run().await, [true, true]);

        expire(None).await;
        assert_eq!(run().await, [true, true, false], "a run that goes out");
        agent_connections::pause(pool, connection, owner)
            .await
            .unwrap();
        assert_eq!(run().await, [true, true, false, true], "skipping again");
        assert_eq!(run().await, [true, true, false, true]);
    }

    #[sqlx::test]
    async fn skipped_runs_dont_count_toward_limits_and_failed_sends_do(pool: PgPool) {
        let owner = user(&pool).await;
        let connection = agent(&pool, owner, &full_access()).await;
        for _ in 0..3 {
            let schedule = once_due(&pool, owner).await;
            made_by(&pool, schedule, connection).await;
        }
        agent_connections::pause(&pool, connection, owner)
            .await
            .unwrap();
        assert_eq!(enqueue(&pool, true).await, 3);

        let counted = || async {
            let counts =
                agent_connections::counts(&pool, connection, RecipientType::Contact, "15550001")
                    .await
                    .unwrap();
            let (sends, _) = agent_connections::usage(&pool, connection).await.unwrap();
            let all = agent_connections::usage_all(&pool, owner).await.unwrap()[&connection].0;
            (counts.chat_sends, counts.connection_sends, sends, all)
        };
        assert_eq!(counted().await, (0, 0, 0, 0));

        sent_by(&pool, owner, connection, 1).await;
        sqlx::query!(
            "UPDATE deliveries SET status = 'failed', attempts = 1, error = 'WhatsApp said no' \
             WHERE connection_id = $1 AND NOT skipped",
            connection
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(counted().await, (1, 1, 1, 1));
    }

    #[sqlx::test]
    async fn a_revoked_agents_kept_schedule_fires_as_the_owners(pool: PgPool) {
        let (owner, connection, schedule) = agents_once(&pool, &full_access()).await;
        agent_connections::delete(&pool, connection, owner, false)
            .await
            .unwrap();

        assert_eq!(enqueue(&pool, false).await, 1);

        let fired = fired(&pool, schedule).await;
        assert_eq!(fired[0].status, "pending");
        assert!(!fired[0].skipped);
        assert_eq!(fired[0].connection_id, None);
    }

    #[sqlx::test]
    async fn the_owners_schedules_fire_whatever_agents_may_do(pool: PgPool) {
        let owner = user(&pool).await;
        let connection = agent(&pool, owner, &full_access()).await;
        agent_connections::pause(&pool, connection, owner)
            .await
            .unwrap();
        let schedule = once_due(&pool, owner).await;

        assert_eq!(enqueue(&pool, false).await, 1);

        let fired = fired(&pool, schedule).await;
        assert_eq!(fired[0].status, "pending");
        assert_eq!(fired[0].connection_id, None);
    }

    #[sqlx::test]
    async fn a_run_waits_while_a_call_of_its_connection_holds_the_lock(pool: PgPool) {
        let (owner, connection, schedule) = agents_once(&pool, &full_access()).await;
        let mut call = pool.begin().await.unwrap();
        agent_connections::lock(&mut *call, connection)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(enqueue(&pool, true).await, 0);
        assert!(fired(&pool, schedule).await.is_empty());
        let row = scheduled_messages::find(&pool, schedule, owner)
            .await
            .unwrap()
            .unwrap();
        assert!(row.enabled);

        call.commit().await.unwrap();
        assert_eq!(enqueue(&pool, true).await, 1);
        assert_eq!(fired(&pool, schedule).await[0].status, "pending");
    }

    #[sqlx::test]
    async fn an_agents_message_to_a_number_goes_only_to_that_number(pool: PgPool) {
        let owner = user(&pool).await;
        let connection = agent(&pool, owner, &full_access()).await;
        queued(&pool, owner).await;
        let sender = FakeSender::answering(vec![]);
        finish(&pool, sender.clone(), claim_one(&pool).await).await;
        sent_by(&pool, owner, connection, 1).await;
        finish(&pool, sender.clone(), claim_one(&pool).await).await;

        assert_eq!(*sender.exact.lock().unwrap(), [false, true]);
    }

    #[test]
    fn a_group_has_one_spelling() {
        let group = RecipientType::Group;
        for id in [
            "120363000000000000@g.us",
            "8801700000000-1600000000@g.us",
            " 120363000000000000@g.us ",
        ] {
            assert_eq!(group.problem(id), None, "{id}");
        }
        assert_eq!(
            group.normalized(" 120363000000000000@g.us "),
            "120363000000000000@g.us"
        );
        for id in [
            "120363000000000000:1@g.us",
            "120363000000000000:0@g.us",
            "120363000000000000.1@g.us",
            "120363000000000000.0:0@g.us",
            "0120363000000000000@g.us",
            "120363000000000000@G.US",
            "120363000000000000@g.us@g.us",
            "120363000000000000@s.whatsapp.net",
            "-1600000000@g.us",
            "8801700000000-@g.us",
            "1-2-3@g.us",
            "abc@g.us",
            "@g.us",
        ] {
            assert!(group.problem(id).is_some(), "{id}");
        }
    }

    #[test]
    fn a_number_with_the_international_prefix_is_the_same_number() {
        let contact = RecipientType::Contact;
        for spelling in [
            "8801700000001",
            "+880 1700-000001",
            "008801700000001",
            "+00 8801700000001",
        ] {
            assert_eq!(contact.problem(spelling), None, "{spelling}");
            assert_eq!(contact.normalized(spelling), "8801700000001", "{spelling}");
        }
        assert_eq!(
            contact.problem("01700000001"),
            Some("must start with its country code, not with 0")
        );
        assert_eq!(
            contact.problem("000801700000001"),
            Some("must start with its country code, not with 0")
        );
    }

    #[sqlx::test]
    async fn an_old_whole_sealed_row_still_sends(pool: PgPool) {
        let owner = user(&pool).await;
        let (_delivery, file_id) = queued_with_bytes(&pool, owner, true).await;
        let sender = FakeSender::answering(vec![]);
        finish(&pool, sender.clone(), claim_one(&pool).await).await;
        assert_eq!(sender.uploaded.lock().unwrap()[0], b"%PDF-1.7");
        assert!(!held(&pool, file_id).await);
    }

    #[sqlx::test]
    async fn a_failed_upload_is_retried_then_fails_for_good(pool: PgPool) {
        let owner = user(&pool).await;
        let (delivery, file_id) = queued_with_file(&pool, owner).await;
        let sender = FakeSender::answering(Vec::new());
        *sender.upload_answers.lock().unwrap() =
            vec![Err(SendFailure::Unreachable), Err(SendFailure::Offline)];
        let mut uploads = Uploads::new();

        uploads.start(&pool, &cipher(), &sender).await.unwrap();
        all_up(&mut uploads, &pool).await;
        let waiting = row(&pool, delivery).await;
        assert_eq!(waiting.status, "pending");
        assert_eq!(waiting.attempts, 1);
        assert!(waiting.waits);
        assert!(held(&pool, file_id).await);
        // Not due yet, so nothing starts on it again
        uploads.start(&pool, &cipher(), &sender).await.unwrap();
        assert_eq!(uploads.under_way.len(), 0);

        sqlx::query!(
            "UPDATE deliveries SET attempts = 5, next_attempt_at = now() WHERE id = $1",
            delivery
        )
        .execute(&pool)
        .await
        .unwrap();
        uploads.start(&pool, &cipher(), &sender).await.unwrap();
        all_up(&mut uploads, &pool).await;
        assert_eq!(row(&pool, delivery).await.status, "failed");
        assert!(!held(&pool, file_id).await);
        assert!(sender.sent.lock().unwrap().is_empty());
    }

    #[sqlx::test]
    async fn an_old_file_sealed_whole_still_goes_up(pool: PgPool) {
        let owner = user(&pool).await;
        queued_with_bytes(&pool, owner, true).await;
        let sender = FakeSender::answering(Vec::new());
        let mut uploads = Uploads::new();
        uploads.start(&pool, &cipher(), &sender).await.unwrap();
        all_up(&mut uploads, &pool).await;
        assert_eq!(uploads.done.values().next().unwrap(), "March.pdf");
        assert_eq!(*sender.uploaded.lock().unwrap(), [b"%PDF-1.7".to_vec()]);
    }

    #[sqlx::test]
    async fn one_account_takes_two_uploads_at_once_and_all_take_four(pool: PgPool) {
        for _ in 0..3 {
            let owner = user(&pool).await;
            for _ in 0..3 {
                queued_with_file(&pool, owner).await;
            }
        }
        let sender = FakeSender::answering(Vec::new());
        let mut uploads = Uploads::new();
        uploads.start(&pool, &cipher(), &sender).await.unwrap();
        assert_eq!(uploads.under_way.len(), 4);
        let mut accounts: HashMap<Uuid, usize> = HashMap::new();
        for (_, owner) in uploads.under_way.values() {
            *accounts.entry(*owner).or_default() += 1;
        }
        assert!(accounts.values().all(|count| *count <= 2), "{accounts:?}");
    }

    async fn text_to(pool: &PgPool, owner: Uuid, recipient: &str) -> Uuid {
        let new = NewDelivery {
            reply_to: None,
            mentions: &[],
            user_id: owner,
            scheduled_message_id: None,
            connection_id: None,
            recipient_type: RecipientType::Contact,
            recipient,
            recipient_name: None,
            body: "after the file",
            react_to: None,
        };
        deliveries::create(pool, new).await.unwrap()
    }

    #[sqlx::test]
    async fn a_file_on_its_way_holds_back_only_its_own_chat(pool: PgPool) {
        let owner = user(&pool).await;
        let (file, _) = queued_with_file(&pool, owner).await;
        let same_chat = text_to(&pool, owner, "15550001").await;
        let other_chat = text_to(&pool, owner, "15550002").await;
        let claim = async |uploaded: &[Uuid]| {
            let claimed = deliveries::claim(&pool, &[], uploaded).await.unwrap();
            let ids: Vec<Uuid> = claimed.iter().map(|delivery| delivery.id).collect();
            ids
        };

        assert_eq!(claim(&[]).await, [other_chat]);
        assert_eq!(claim(&[]).await, [] as [Uuid; 0]);
        assert_eq!(claim(&[file]).await, [file]);
        assert_eq!(claim(&[]).await, [same_chat]);
    }

    #[sqlx::test]
    async fn the_scheduler_sends_a_file_and_the_messages_around_it(pool: PgPool) {
        let owner = user(&pool).await;
        queued_with_file(&pool, owner).await;
        text_to(&pool, owner, "15550001").await;
        text_to(&pool, owner, "15550002").await;
        let sender = FakeSender::answering(Vec::new());
        let scheduler = Scheduler::spawn(pool.clone(), cipher(), sender.clone(), true);
        let mut tries = 0;
        while sender.sent.lock().unwrap().len() < 3 && tries < 200 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            tries += 1;
        }
        scheduler.shutdown().await;

        let sent = sender.sent.lock().unwrap().clone();
        let numbers: Vec<&str> = sent.iter().map(|(_, number)| number.as_str()).collect();
        assert_eq!(numbers.len(), 3, "{numbers:?}");
        let files = sender.files.lock().unwrap().clone();
        let to_the_file_s_chat: Vec<Option<&str>> = files
            .iter()
            .zip(&numbers)
            .filter(|(_, number)| **number == "15550001")
            .map(|(file, _)| file.as_deref())
            .collect();
        assert_eq!(to_the_file_s_chat, [Some("March.pdf"), None]);
    }
}
