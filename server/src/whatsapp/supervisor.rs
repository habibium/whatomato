//! One task per user's WhatsApp account. It runs the account's client, feeds the client's events
//! and the user's commands through [`status::next`], and carries out the effects in order.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::Duration,
};

use anyhow::{Context as _, anyhow};
use chrono::{DateTime, TimeDelta, Utc};
use sqlx::PgPool;
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::AbortHandle,
    time::{Instant, sleep_until, timeout},
};
use url::Url;
use uuid::Uuid;
use whatsapp_rust::{
    CacheConfig, DeregistrationSkipReason, MediaRetryResult, MediaReuploadRequest, MessageId,
    MessageRef, MsgSecretPolicy, PresencePolicy, SendError, SendOptions, SendRequest, Server,
    UploadOptions,
    download::{ClientDownloadError, DownloadLimits},
    http::{HttpClient, UreqHttpClient},
    pair_code::PairCodeOptions,
    prelude::{
        Bot, BotHandle, Client, DeregistrationOutcome, Event as LibraryEvent, EventKind, Jid, wa,
    },
    wacore::{
        download::MediaDecryptionError,
        proto_helpers::{MessageBuilderExt, build_quote_context_with_info, build_reaction_message},
        store::{DevicePropsOverride, device::default_history_sync_config},
        types::message::AddressingMode,
    },
};

use super::{
    alerts,
    contacts::{self, Changes, Feed},
    inbox::{Body, History, Inbox, Kind},
    media::{FILE_MAX, FileGone, FileKind, MediaRef, OutgoingFile, file_message},
    pictures::{Image, Pictures},
    status::{self, Alert, Code, Effect, Event, Method, Refused, Status, StopReason},
    store::PgStore,
    tags,
};
use crate::{
    crypto::Cipher,
    db::{message_history, whatsapp_accounts},
    email::Mailer,
};

/// Shown on the phone as "Google Chrome (Whatomato)" after QR linking
const DEVICE_NAME: &str = "Whatomato";
/// How far back a full sync asks for when the owner keeps everything; phones seem to stop near 3
/// years, and asking for more does no harm
const FULL_SYNC_DAYS_MAX: u32 = 3650;
/// How long linking may take either way; QR codes alone run out after about 160 seconds
const PAIRING_LIMIT: Duration = Duration::from_mins(5);
/// A graceful stop flushes the device and pending writes; past this the client is aborted
const STOP_LIMIT: Duration = Duration::from_secs(15);
/// How long an unlink waits for a stopped or reconnecting client to come online to tell WhatsApp
const LOGOUT_CONNECT_LIMIT: Duration = Duration::from_secs(20);
const LOGOUT_ATTEMPTS: u32 = 2;

/// How an unlink's wait for its client ended
enum Online {
    Connected,
    /// WhatsApp says the device is no longer linked, so nothing is left to remove
    AlreadyGone,
    TimedOut,
}
const FIRST_RESTART_DELAY: Duration = Duration::from_secs(5);
const MAX_RESTART_DELAY: Duration = Duration::from_mins(10);
/// For listing groups and sending through a connected client
const REQUEST_LIMIT: Duration = Duration::from_secs(30);
/// From handing a message to the library to WhatsApp acknowledging it
const SEND_LIMIT: Duration = Duration::from_secs(20);
/// Taking a file of up to 16 MB to WhatsApp's servers
const UPLOAD_LIMIT: Duration = Duration::from_secs(120);
const TEST_MESSAGE: &str = "Whatomato test: your WhatsApp is linked. You can delete this.";
/// Upstream's `manual_presence` example found a daily window this long clears the stale activity and
/// expiry warning a never-online device shows on the phone; it's empirical, not a WhatsApp rule
const PRESENCE_PULSE: Duration = Duration::from_secs(45);
const PRESENCE_EVERY: Duration = Duration::from_hours(24);
/// The first pulse after connecting comes this long at most, spread by user
const FIRST_PULSE_WITHIN: Duration = Duration::from_hours(6);
/// WhatsApp logs out a device offline for about 30 days, by secondary sources; its help pages don't
/// pin the number down, so a paused account shows up well before that
const KEEPALIVE_EVERY: Duration = Duration::from_hours(7 * 24);
const KEEPALIVE_RETRY: Duration = Duration::from_hours(1);
/// Long enough to connect, take in what queued up and finish a presence pulse
const KEEPALIVE_WINDOW: Duration = Duration::from_mins(2);

const WATCHED: [EventKind; 15] = [
    EventKind::PairingQrCode,
    EventKind::PairingCode,
    EventKind::PairingCodeRefresh,
    EventKind::PairingCodeError,
    EventKind::PairingQrCodesExhausted,
    EventKind::PairSuccess,
    EventKind::PairError,
    EventKind::Connected,
    EventKind::Disconnected,
    EventKind::LoggedOut,
    EventKind::StreamReplaced,
    EventKind::TemporaryBan,
    EventKind::ClientOutdated,
    EventKind::ConnectFailure,
    EventKind::ServerAck,
];

/// What every supervisor shares
#[derive(Clone)]
pub struct Context {
    pub pool: PgPool,
    pub cipher: Cipher,
    pub mailer: Mailer,
    pub app_url: Arc<Url>,
    pub(super) http: Arc<dyn HttpClient>,
    /// The WhatsApp Web version fetched for every client, the last one that worked; until the
    /// first fetch, each client fetches its own
    pub(super) version: Arc<RwLock<Option<(u32, u32, u32)>>>,
    /// Set when `AGENT_READING` is on; without it no inbound message is looked at
    pub(super) inbox: Option<Inbox>,
}

impl Context {
    #[must_use]
    pub fn new(pool: PgPool, cipher: Cipher, mailer: Mailer, app_url: Arc<Url>) -> Self {
        Self {
            pool,
            cipher,
            mailer,
            app_url,
            http: Arc::new(UreqHttpClient::new()),
            version: Arc::default(),
            inbox: None,
        }
    }

    /// Keeps the messages of the chats agent connections may read
    #[must_use]
    pub fn with_inbox(mut self, inbox: Inbox) -> Self {
        self.inbox = Some(inbox);
        self
    }
}

#[derive(Debug)]
pub enum CommandError {
    /// The command doesn't fit the account's status
    Refused,
    /// Listing groups and sending need a connected client
    NotConnected,
    /// The supervisor has ended, which only happens at shutdown
    Gone,
    Failed(anyhow::Error),
}

pub struct Group {
    pub id: String,
    pub name: String,
}

/// The message a reply quotes
#[derive(Debug)]
pub struct Quote {
    pub message_id: String,
    /// As WhatsApp addressed whoever wrote it
    pub sender_jid: String,
    pub text: Option<String>,
}

/// What a text carries beside its body
#[derive(Debug, Default)]
pub struct Extras {
    pub quote: Option<Quote>,
    /// The numbers it tags, each written as `@number` in the body
    pub mentions: Vec<String>,
    /// A picture or file the body is the caption of
    pub file: Option<OutgoingFile>,
}

/// Where a message goes
#[derive(Debug)]
pub enum Recipient {
    /// A phone number's digits
    Number(String),
    /// A phone number's digits, refused when WhatsApp has the person under another number
    ExactNumber(String),
    /// A group's id
    Group(String),
}

/// Why a message didn't go out. The text shows in the delivery history, so it never carries the
/// library's own errors, which name numbers.
#[derive(Debug, thiserror::Error)]
pub enum SendFailure {
    #[error("WhatsApp wasn't connected")]
    Offline,
    #[error("WhatsApp couldn't take this message")]
    Unreachable,
    #[error("WhatsApp isn't linked")]
    NotLinked,
    #[error("WhatsApp is paused")]
    Paused,
    #[error("WhatsApp has stopped; reconnect it on the WhatsApp page")]
    Stopped,
    #[error("This number isn't on WhatsApp")]
    NotOnWhatsApp,
    #[error(
        "Not sent: WhatsApp has this person under a different number than the one given. A message \
         an agent sends goes only to a number written exactly as WhatsApp has it, so that the \
         chat's rules apply. Check the number saved for this contact."
    )]
    OtherNumber,
    #[error("WhatsApp rejected this message (error {0})")]
    Rejected(String),
    #[error("WhatsApp didn't confirm this message, so it may or may not have gone out")]
    Unconfirmed,
    #[error("Its picture or file was no longer kept, so it wasn't sent")]
    FileGone,
    #[error("The message it reacts to is no longer kept, so it wasn't sent")]
    TargetGone,
    #[error("This message couldn't be sent")]
    Failed,
}

impl SendFailure {
    /// Whether another try could work, and can't repeat a message that went out
    #[must_use]
    pub const fn can_retry(&self) -> bool {
        matches!(self, Self::Offline | Self::Unreachable)
    }

    /// The refusal for a send the account can't take on: the failures of [`Self::for_status`]
    #[must_use]
    pub const fn unavailable(&self) -> &'static str {
        match self {
            Self::Paused => "WhatsApp is paused",
            Self::Stopped => "WhatsApp has stopped; reconnect it on the WhatsApp page",
            _ => "WhatsApp isn't linked",
        }
    }

    /// Why an account in `status` can't send, if it's for the user to fix
    #[must_use]
    pub const fn for_status(status: &Status) -> Option<Self> {
        match status {
            Status::Connected { .. } | Status::Syncing { .. } | Status::Reconnecting { .. } => None,
            Status::Paused { .. } => Some(Self::Paused),
            Status::Stopped { .. } => Some(Self::Stopped),
            Status::NotLinked | Status::LinkEnded(_) | Status::Pairing(_) => Some(Self::NotLinked),
        }
    }
}

/// Every error here means the message never reached the wire, so trying again can't repeat it
impl From<SendError> for SendFailure {
    fn from(error: SendError) -> Self {
        match error {
            SendError::Client(_) | SendError::NotLoggedIn => Self::Offline,
            SendError::Iq(_)
            | SendError::NoRecipientDevice(_)
            | SendError::PrimaryDeviceRejected(_) => Self::Unreachable,
            _ => Self::Failed,
        }
    }
}

/// Sends waiting for WhatsApp's acknowledgement, by message id. `send` returning `Ok` proves nothing:
/// the library resolves it even for a send WhatsApp goes on to reject.
#[derive(Clone, Default)]
struct Acks(Arc<Mutex<HashMap<String, oneshot::Sender<Option<String>>>>>);

impl Acks {
    /// Resolves with WhatsApp's error code, if it rejected the message
    fn expect(&self, id: &str) -> oneshot::Receiver<Option<String>> {
        let (settle, settled) = oneshot::channel();
        self.lock().insert(id.to_owned(), settle);
        settled
    }

    fn settle(&self, id: &str, error: Option<String>) {
        let waiting = self.lock().remove(id);
        if let Some(waiting) = waiting {
            let _ = waiting.send(error);
        }
    }

    fn forget(&self, id: &str) {
        self.lock().remove(id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, oneshot::Sender<Option<String>>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Talks to one account's supervisor; the task ends when it's told to shut down or every clone of
/// this is dropped
#[derive(Clone)]
pub struct Handle {
    commands: mpsc::Sender<Command>,
    status: watch::Receiver<Status>,
}

enum Command {
    /// Link, Cancel, Pause or Resume
    Change(Event, oneshot::Sender<Result<(), CommandError>>),
    Unlink(oneshot::Sender<Result<bool, CommandError>>),
    Groups(oneshot::Sender<Result<Vec<Group>, CommandError>>),
    Picture(Jid, oneshot::Sender<Option<Image>>),
    SendTestMessage(oneshot::Sender<Result<(), CommandError>>),
    Download(
        Box<Download>,
        oneshot::Sender<Result<Vec<u8>, CommandError>>,
    ),
    Send(
        Recipient,
        String,
        Extras,
        oneshot::Sender<Result<(), SendFailure>>,
    ),
    React(
        Recipient,
        ReactTarget,
        String,
        oneshot::Sender<Result<(), SendFailure>>,
    ),
    Shutdown(oneshot::Sender<()>),
}

/// The kept message a reaction is for
#[derive(Debug)]
pub struct ReactTarget {
    pub message_id: String,
    pub from_me: bool,
    /// As WhatsApp addressed whoever wrote it, which a group needs to tell whose it is
    pub sender_jid: String,
}

impl Handle {
    #[must_use]
    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }

    /// # Errors
    /// [`CommandError::Refused`] unless the account is unlinked; `Failed` if no client could start.
    pub async fn link(&self, method: Method) -> Result<(), CommandError> {
        self.change(Event::Link(method)).await
    }

    /// # Errors
    /// [`CommandError::Refused`] unless the account is pairing.
    pub async fn cancel(&self) -> Result<(), CommandError> {
        self.change(Event::Cancel).await
    }

    /// # Errors
    /// [`CommandError::Refused`] unless a client runs for a linked device.
    pub async fn pause(&self) -> Result<(), CommandError> {
        self.change(Event::Pause).await
    }

    /// # Errors
    /// [`CommandError::Refused`] unless the account is paused or stopped.
    pub async fn resume(&self) -> Result<(), CommandError> {
        self.change(Event::Resume).await
    }

    /// Whether WhatsApp confirmed removing the device. When it didn't, the user has to remove it
    /// under Linked devices on the phone.
    ///
    /// # Errors
    /// [`CommandError::Refused`] while nothing is linked.
    pub async fn unlink(&self) -> Result<bool, CommandError> {
        self.ask(Command::Unlink).await?
    }

    /// # Errors
    /// [`CommandError::NotConnected`] unless connected; `Failed` if WhatsApp doesn't answer.
    pub async fn groups(&self) -> Result<Vec<Group>, CommandError> {
        self.ask(Command::Groups).await?
    }

    /// A received picture or file, fetched from WhatsApp. One WhatsApp no longer has is asked of
    /// the phone again.
    ///
    /// # Errors
    /// [`CommandError::NotConnected`] unless connected; `Failed` when neither has it any more or it
    /// passes [`FILE_MAX`].
    pub async fn download(&self, download: Download) -> Result<Vec<u8>, CommandError> {
        self.ask(|reply| Command::Download(Box::new(download), reply))
            .await?
    }

    /// A contact's or group's picture: from memory, else from WhatsApp while connected
    pub async fn picture(&self, jid: Jid) -> Option<Image> {
        self.ask(|reply| Command::Picture(jid, reply))
            .await
            .ok()
            .flatten()
    }

    /// Sends a short text to the account's own number, to prove the link works
    ///
    /// # Errors
    /// [`CommandError::NotConnected`] unless connected; `Failed` if the send fails.
    pub async fn send_test_message(&self) -> Result<(), CommandError> {
        self.ask(Command::SendTestMessage).await?
    }

    /// Sends `body`, and answers once WhatsApp has acknowledged it
    ///
    /// # Errors
    /// Why it didn't go out, or may not have.
    pub async fn send_text(
        &self,
        to: Recipient,
        body: String,
        extras: Extras,
    ) -> Result<(), SendFailure> {
        self.ask(|reply| Command::Send(to, body, extras, reply))
            .await
            .map_err(|_| SendFailure::Offline)?
    }

    /// Reacts to `target` with `emoji`, an empty one taking the owner's reaction back, and
    /// answers once WhatsApp has acknowledged it
    ///
    /// # Errors
    /// Why it didn't go out, or may not have.
    pub async fn react(
        &self,
        to: Recipient,
        target: ReactTarget,
        emoji: String,
    ) -> Result<(), SendFailure> {
        self.ask(|reply| Command::React(to, target, emoji, reply))
            .await
            .map_err(|_| SendFailure::Offline)?
    }

    /// Stops the client and ends the task. The link stays for the next start.
    pub async fn shutdown(&self) {
        let _ = self.ask(Command::Shutdown).await;
    }

    async fn change(&self, event: Event) -> Result<(), CommandError> {
        self.ask(|reply| Command::Change(event, reply)).await?
    }

    async fn ask<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, CommandError> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(command(reply))
            .await
            .map_err(|_| CommandError::Gone)?;
        answer.await.map_err(|_| CommandError::Gone)
    }
}

/// Starts the supervisor for `user_id`'s account, if any, which is in `status`.
///
/// A linked account that isn't paused connects after `start_in`, so a boot can space out its
/// connections, and a paused one runs its keepalive at `keepalive_at`, `start_in` at the soonest.
/// No client starts before `may_connect` turns true.
#[must_use]
pub fn spawn(
    context: Context,
    user_id: Uuid,
    account_id: Option<Uuid>,
    status: Status,
    start_in: Duration,
    keepalive_at: Option<DateTime<Utc>>,
    may_connect: watch::Receiver<bool>,
) -> Handle {
    let restart_at =
        matches!(status, Status::Reconnecting { .. }).then(|| Instant::now() + start_in);
    let keepalive_at = keepalive_at
        .filter(|_| matches!(status, Status::Paused { .. }))
        .map(|at| {
            let wait = (at - Utc::now()).to_std().unwrap_or_default();
            Instant::now() + wait.max(start_in)
        });
    let (commands_tx, commands) = mpsc::channel(16);
    let (status_tx, status_rx) = watch::channel(status);
    let (events_tx, events) = mpsc::unbounded_channel();
    let contacts = contacts::spawn_writer(context.pool.clone(), context.cipher.clone());
    tokio::spawn(
        Supervisor {
            context,
            contacts,
            pictures: Arc::new(Pictures::new()),
            user_id,
            account_id,
            status: status_tx,
            commands,
            events_tx,
            events,
            may_connect,
            acks: Acks::default(),
            client: None,
            generation: 0,
            restarts: 0,
            restart_at,
            pairing_deadline: None,
            keepalive_at,
            keepalive_ends: None,
            keepalive_connected: false,
        }
        .run(),
    );
    Handle {
        commands: commands_tx,
        status: status_rx,
    }
}

struct Supervisor {
    context: Context,
    contacts: Changes,
    pictures: Arc<Pictures>,
    user_id: Uuid,
    /// `None` until the first link, and again once an unlink deletes the row
    account_id: Option<Uuid>,
    status: watch::Sender<Status>,
    commands: mpsc::Receiver<Command>,
    // Unbounded: a callback blocked on a full channel could stall the client the loop waits on
    events_tx: mpsc::UnboundedSender<(u64, Event)>,
    events: mpsc::UnboundedReceiver<(u64, Event)>,
    /// Turns true once this server holds the lock that keeps other servers' clients off these keys
    may_connect: watch::Receiver<bool>,
    acks: Acks,
    client: Option<Running>,
    /// Counts the clients started, so events from an older one are ignored
    generation: u64,
    restarts: u32,
    restart_at: Option<Instant>,
    pairing_deadline: Option<Instant>,
    keepalive_at: Option<Instant>,
    /// When the keepalive's client stops, while one runs
    keepalive_ends: Option<Instant>,
    keepalive_connected: bool,
}

struct Running {
    handle: BotHandle,
    client: Arc<Client>,
    presence: Option<AbortOnDrop>,
    contacts_import: Option<AbortOnDrop>,
}

impl Running {
    fn new(handle: BotHandle) -> Self {
        Self {
            client: handle.client(),
            handle,
            presence: None,
            contacts_import: None,
        }
    }
}

/// Ends a task when its owner goes, as a client's presence pulse must end with the client
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

enum Wake {
    Command(Command),
    Event(u64, Event),
    ClientEnded,
    Restart,
    PairingTimedOut,
    KeepaliveDue,
    KeepaliveEnded,
    HandlesDropped,
}

impl Supervisor {
    async fn run(mut self) {
        loop {
            let wake = tokio::select! {
                // In order, so a terminal event is handled before the end of the client it explains
                biased;
                command = self.commands.recv() => command.map_or(Wake::HandlesDropped, Wake::Command),
                Some((generation, event)) = self.events.recv() => Wake::Event(generation, event),
                () = finished(&mut self.client) => Wake::ClientEnded,
                () = at(self.restart_at) => Wake::Restart,
                () = at(self.pairing_deadline) => Wake::PairingTimedOut,
                () = at(self.keepalive_at) => Wake::KeepaliveDue,
                () = at(self.keepalive_ends) => Wake::KeepaliveEnded,
            };
            match wake {
                Wake::Command(Command::Change(event, reply)) => {
                    let _ = reply.send(self.handle(event).await.map(drop));
                }
                Wake::Command(Command::Unlink(reply)) => {
                    let _ = reply.send(self.handle(Event::Unlink).await);
                }
                Wake::Command(Command::Groups(reply)) => self.groups(reply),
                Wake::Command(Command::Picture(jid, reply)) => self.picture(jid, reply),
                Wake::Command(Command::SendTestMessage(reply)) => self.send_test_message(reply),
                Wake::Command(Command::Download(download, reply)) => {
                    self.download(*download, reply);
                }
                Wake::Command(Command::Send(to, body, extras, reply)) => {
                    self.send(to, body, extras, reply);
                }
                Wake::Command(Command::React(to, target, emoji, reply)) => {
                    self.react(to, target, emoji, reply);
                }
                Wake::Command(Command::Shutdown(reply)) => {
                    self.stop_client().await;
                    let _ = reply.send(());
                    return;
                }
                Wake::HandlesDropped => {
                    self.stop_client().await;
                    return;
                }
                Wake::Event(generation, event) if generation == self.generation => {
                    if event == Event::Connected {
                        self.restarts = 0;
                        self.keepalive_connected = true;
                        self.keep_presence_fresh();
                        self.import_contacts();
                    }
                    let _ = self.handle(event).await;
                }
                Wake::Event(..) => {}
                Wake::ClientEnded => {
                    self.client = None;
                    let _ = self.handle(Event::ClientEnded).await;
                }
                Wake::Restart => {
                    self.restart_at = None;
                    if let Err(error) = self.start_client().await {
                        tracing::warn!(user_id = %self.user_id, "WhatsApp client failed to restart: {error:#}");
                        self.schedule_restart();
                    }
                }
                Wake::PairingTimedOut => {
                    self.pairing_deadline = None;
                    let _ = self.handle(Event::PairingTimedOut).await;
                }
                Wake::KeepaliveDue => {
                    self.keepalive_at = None;
                    let _ = self.handle(Event::KeepaliveDue).await;
                }
                Wake::KeepaliveEnded => self.end_keepalive().await,
            }
        }
    }

    /// Moves the status for `event` and carries out the effects. The answer says whether WhatsApp
    /// confirmed an unlink.
    async fn handle(&mut self, event: Event) -> Result<bool, CommandError> {
        let current = self.status.borrow().clone();
        let (next, effects) =
            status::next(&current, event).map_err(|Refused| CommandError::Refused)?;
        self.set_status(next);
        self.apply(effects).await
    }

    fn set_status(&mut self, next: Status) {
        let was_pairing = matches!(*self.status.borrow(), Status::Pairing(_));
        match next {
            Status::Pairing(_) if !was_pairing => {
                self.pairing_deadline = Some(Instant::now() + PAIRING_LIMIT);
            }
            Status::Pairing(_) => {}
            _ => self.pairing_deadline = None,
        }
        if !matches!(next, Status::Reconnecting { .. }) {
            self.restart_at = None;
        }
        if !matches!(next, Status::Paused { .. }) {
            self.keepalive_at = None;
            self.keepalive_ends = None;
        }
        self.status.send_replace(next);
    }

    /// Carries out every effect even when starting the client fails, so a resume still clears the
    /// pause while its client retries
    async fn apply(&mut self, effects: Vec<Effect>) -> Result<bool, CommandError> {
        let mut told_whatsapp = false;
        let mut failed = None;
        for effect in effects {
            match effect {
                Effect::StartClient => {
                    if let Err(error) = self.start_client().await {
                        tracing::warn!(user_id = %self.user_id, "WhatsApp client failed to start: {error:#}");
                        self.after_failed_start();
                        failed = Some(error);
                    }
                }
                Effect::RestartClient => self.schedule_restart(),
                Effect::StartKeepalive => self.start_keepalive().await,
                Effect::StopClient => self.stop_client().await,
                Effect::LogOut => told_whatsapp = self.log_out().await,
                Effect::RequestPairCode => self.request_pair_code().await,
                Effect::SaveLink { phone_number } => {
                    if let Some(account_id) = self.account_id {
                        let saved = whatsapp_accounts::save_link(
                            &self.context.pool,
                            account_id,
                            &phone_number,
                        )
                        .await;
                        self.log_failed_write("the link", saved);
                    }
                }
                Effect::SavePaused => {
                    self.keepalive_at = Some(Instant::now() + KEEPALIVE_EVERY);
                    if let Some(account_id) = self.account_id {
                        let saved = whatsapp_accounts::pause(
                            &self.context.pool,
                            account_id,
                            next_keepalive(),
                        )
                        .await;
                        self.log_failed_write("the pause", saved);
                    }
                }
                Effect::SaveResumed => {
                    if let Some(account_id) = self.account_id {
                        let saved = whatsapp_accounts::resume(&self.context.pool, account_id).await;
                        self.log_failed_write("the resume", saved);
                    }
                }
                Effect::SaveStopped(reason) => self.save_stop(&reason).await,
                Effect::Forget => {
                    self.pictures.clear();
                    if let Some(account_id) = self.account_id.take() {
                        let deleted =
                            whatsapp_accounts::delete(&self.context.pool, account_id).await;
                        self.log_failed_write("the unlink", deleted);
                    }
                }
                Effect::Alert(alert) => self.alert(alert),
            }
        }
        failed.map_or(Ok(told_whatsapp), |error| Err(CommandError::Failed(error)))
    }

    async fn start_keepalive(&mut self) {
        self.keepalive_connected = false;
        match self.start_client().await {
            Ok(()) => self.keepalive_ends = Some(Instant::now() + KEEPALIVE_WINDOW),
            Err(error) => {
                tracing::warn!(user_id = %self.user_id, "WhatsApp keepalive failed to start: {error:#}");
                self.keepalive_at = Some(Instant::now() + KEEPALIVE_RETRY);
            }
        }
    }

    /// Only a connection counts, so one that never came up tries again soon
    async fn end_keepalive(&mut self) {
        self.keepalive_ends = None;
        self.stop_client().await;
        if !self.keepalive_connected {
            tracing::warn!(user_id = %self.user_id, "WhatsApp keepalive didn't connect");
            self.keepalive_at = Some(Instant::now() + KEEPALIVE_RETRY);
            return;
        }
        self.keepalive_at = Some(Instant::now() + KEEPALIVE_EVERY);
        if let Some(account_id) = self.account_id {
            let saved =
                whatsapp_accounts::save_keepalive(&self.context.pool, account_id, next_keepalive())
                    .await;
            self.log_failed_write("the keepalive", saved);
        }
    }

    /// Only a takeover or a ban needs the user, so only they are kept; a deploy may fix the rest
    async fn save_stop(&self, reason: &StopReason) {
        let (name, until) = match reason {
            StopReason::Replaced => ("replaced", None),
            StopReason::TemporaryBan { until } => ("temporary_ban", Some(*until)),
            StopReason::Outdated | StopReason::Refused => return,
        };
        if let Some(account_id) = self.account_id {
            let saved =
                whatsapp_accounts::save_stop(&self.context.pool, account_id, name, until).await;
            self.log_failed_write("the stop", saved);
        }
    }

    /// Emails the owner beside the loop, which a slow mail lookup mustn't hold up
    fn alert(&self, alert: Alert) {
        let Context {
            pool,
            mailer,
            app_url,
            ..
        } = self.context.clone();
        let user_id = self.user_id;
        tokio::spawn(async move {
            if let Err(error) = alerts::send(&pool, &mailer, &app_url, user_id, alert).await {
                tracing::error!(%user_id, "couldn't email a WhatsApp alert: {error:#}");
            }
        });
    }

    fn log_failed_write(&self, what: &str, result: sqlx::Result<()>) {
        if let Err(error) = result {
            tracing::error!(user_id = %self.user_id, "couldn't save {what} for a WhatsApp account: {error}");
        }
    }

    /// A client that can't start leaves pairing for good, while a linked one tries again later
    fn after_failed_start(&mut self) {
        let status = self.status.borrow().clone();
        match status {
            Status::Pairing(_) => self.set_status(Status::NotLinked),
            Status::Reconnecting { .. } => self.schedule_restart(),
            _ => {}
        }
    }

    fn schedule_restart(&mut self) {
        let delay = FIRST_RESTART_DELAY
            .saturating_mul(2_u32.saturating_pow(self.restarts))
            .min(MAX_RESTART_DELAY);
        self.restarts = self.restarts.saturating_add(1);
        self.restart_at = Some(Instant::now() + delay);
    }

    async fn start_client(&mut self) -> anyhow::Result<()> {
        // Two clients on one store would knock each other off and corrupt its Signal state
        self.stop_client().await;
        self.restart_at = None;
        self.may_connect
            .wait_for(|open| *open)
            .await
            .map_err(|_| anyhow!("WhatsApp is shutting down"))?;
        let account_id = if let Some(account_id) = self.account_id {
            account_id
        } else {
            let account =
                whatsapp_accounts::find_or_create(&self.context.pool, self.user_id).await?;
            self.account_id = Some(account.id);
            account.id
        };
        self.generation += 1;
        let generation = self.generation;
        let events = self.events_tx.clone();
        let acks = self.acks.clone();
        let history = match &self.context.inbox {
            Some(inbox) => {
                let history = History::from_stored(
                    message_history::find(&self.context.pool, self.user_id).await?,
                );
                // Ahead of the reload, since the phone sends its history right after linking
                inbox.readers().set_history(account_id, history);
                history
            }
            None => History::Off,
        };

        let mut cache = CacheConfig::default();
        cache.msg_secret_policy = MsgSecretPolicy::Disabled;
        let mut builder = Bot::builder()
            .with_backend(PgStore::new(
                self.context.pool.clone(),
                self.context.cipher.clone(),
                account_id,
            ))
            .with_device_props(device_props(history))
            .with_presence_policy(PresencePolicy::Manual)
            .with_cache_config(cache)
            .with_http_client_arc(Arc::clone(&self.context.http))
            .with_event_handler(Feed::new(account_id, self.contacts.clone()))
            .on_event_for(&WATCHED, move |event, _client| {
                let events = events.clone();
                let acks = acks.clone();
                async move {
                    if let LibraryEvent::ServerAck(ack) = &*event {
                        // Receipts and calls are acknowledged too, under their own ids
                        if ack.class.as_deref() == Some("message") {
                            acks.settle(&ack.id, ack.error.clone());
                        }
                    } else if let Some(event) = translate(&event) {
                        // Fails only once the supervisor has ended, when nobody needs the event
                        let _ = events.send((generation, event));
                    }
                }
            });
        builder = match &self.context.inbox {
            Some(inbox) => builder
                .with_event_handler(inbox.feed(account_id))
                .with_history_sync_admission(inbox.admission(account_id))
                .with_history_sync_capture_hook(inbox.capture(account_id)),
            None => builder.skip_history_sync(),
        };
        if let Some(number) = self.pairing_number() {
            builder = builder.with_pair_code(pair_code_options(&number));
        }
        let version = *self
            .context
            .version
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(version) = version {
            builder = builder.with_version(version);
        }
        self.client = Some(Running::new(builder.build().await?.spawn()));
        Ok(())
    }

    /// Flushes the client's state and waits for it to let go of the store
    async fn stop_client(&mut self) {
        let Some(Running {
            handle,
            client,
            presence,
            contacts_import,
        }) = self.client.take()
        else {
            return;
        };
        drop((presence, contacts_import));
        let released = client.store_release();
        drop(client);
        // Dropping the handle when time runs out aborts the client
        match timeout(STOP_LIMIT, handle.shutdown()).await {
            Ok(report) if report.shutdown.device.is_err() => {
                tracing::warn!(user_id = %self.user_id, "WhatsApp device state didn't flush on stop");
            }
            Ok(_) => {}
            Err(_) => {
                tracing::warn!(user_id = %self.user_id, "WhatsApp client didn't stop in time; aborted");
            }
        }
        let _ = timeout(STOP_LIMIT, released.wait()).await;
    }

    /// Asks WhatsApp to remove the device, then stops the client. A paused or stopped account gets
    /// a client just long enough to say so, and one that's reconnecting is given time to. Tried
    /// twice: a miss leaves the device under Linked devices on the phone, with its keys gone here.
    /// True when WhatsApp confirmed the removal, or says the device is already gone.
    async fn log_out(&mut self) -> bool {
        for attempt in 1..=LOGOUT_ATTEMPTS {
            match self.try_log_out().await {
                Ok(()) => return true,
                Err(why) => {
                    tracing::warn!(user_id = %self.user_id, attempt, "WhatsApp wasn't told of an unlink: {why}");
                }
            }
        }
        false
    }

    /// One try at [`Self::log_out`]; the error says why WhatsApp wasn't told, for the log
    async fn try_log_out(&mut self) -> Result<(), String> {
        let connected = if let Some(running) = &self.client {
            running.client.is_socket_connected()
        } else {
            if let Err(error) = self.start_client().await {
                self.stop_client().await;
                return Err(format!("its client didn't start: {error:#}"));
            }
            false
        };
        if !connected {
            match self.wait_online().await {
                Online::Connected => {}
                Online::AlreadyGone => {
                    self.stop_client().await;
                    return Ok(());
                }
                Online::TimedOut => {
                    self.stop_client().await;
                    return Err("its client didn't connect in time".to_owned());
                }
            }
        }
        let Some(Running {
            handle,
            client,
            presence,
            contacts_import,
        }) = self.client.take()
        else {
            return Err("its client had ended".to_owned());
        };
        drop((presence, contacts_import));
        let released = client.store_release();
        let report = timeout(STOP_LIMIT, client.logout()).await;
        drop(client);
        let _ = timeout(STOP_LIMIT, handle.shutdown()).await;
        let _ = timeout(STOP_LIMIT, released.wait()).await;
        match report.map(|report| report.deregistration) {
            Ok(DeregistrationOutcome::Confirmed) => Ok(()),
            Ok(DeregistrationOutcome::Failed { source }) => {
                Err(format!("WhatsApp didn't confirm it: {source}"))
            }
            Ok(DeregistrationOutcome::NotAttempted(DeregistrationSkipReason::Offline)) => {
                Err("the connection dropped before it could be said".to_owned())
            }
            Ok(_) => Err("the device has no WhatsApp identity to remove".to_owned()),
            Err(_) => Err("WhatsApp didn't answer in time".to_owned()),
        }
    }

    async fn wait_online(&mut self) -> Online {
        let generation = self.generation;
        let online = async {
            while let Some((from, event)) = self.events.recv().await {
                if from != generation {
                    continue;
                }
                match event {
                    Event::Connected => return Online::Connected,
                    Event::LoggedOut => return Online::AlreadyGone,
                    _ => {}
                }
            }
            Online::TimedOut
        };
        timeout(LOGOUT_CONNECT_LIMIT, online)
            .await
            .unwrap_or(Online::TimedOut)
    }

    /// Starts the client's daily presence pulse, or after a reconnect marks it unavailable again in
    /// case the drop cut a pulse short
    fn keep_presence_fresh(&mut self) {
        // A keepalive's client doesn't last until a spread-out pulse
        let first_in = if matches!(*self.status.borrow(), Status::Paused { .. }) {
            Duration::ZERO
        } else {
            Duration::from_secs(
                u64::try_from(self.user_id.as_u128() % u128::from(FIRST_PULSE_WITHIN.as_secs()))
                    .unwrap_or_default(),
            )
        };
        let Some(running) = &mut self.client else {
            return;
        };
        let client = Arc::clone(&running.client);
        if running.presence.is_some() {
            tokio::spawn(async move {
                let _ = client.presence().set_unavailable().await;
            });
        } else {
            running.presence = Some(AbortOnDrop(
                tokio::spawn(pulse_presence(client, first_in)).abort_handle(),
            ));
        }
    }

    /// A keepalive's client is gone before a replay would finish, so a paused account waits
    fn import_contacts(&mut self) {
        if matches!(*self.status.borrow(), Status::Paused { .. }) {
            return;
        }
        let (Some(running), Some(account_id)) = (&mut self.client, self.account_id) else {
            return;
        };
        if running
            .contacts_import
            .as_ref()
            .is_some_and(|task| !task.0.is_finished())
        {
            return;
        }
        let import = contacts::import_once(
            Arc::clone(&running.client),
            self.context.pool.clone(),
            account_id,
            self.contacts.clone(),
        );
        running.contacts_import = Some(AbortOnDrop(tokio::spawn(import).abort_handle()));
    }

    async fn request_pair_code(&self) {
        let (Some(running), Some(number)) = (&self.client, self.pairing_number()) else {
            return;
        };
        // The error can carry the number, so it stays out of the log
        if running
            .client
            .pair_with_code(pair_code_options(&number))
            .await
            .is_err()
        {
            tracing::warn!(user_id = %self.user_id, "WhatsApp pair code request failed");
        }
    }

    fn pairing_number(&self) -> Option<String> {
        match &*self.status.borrow() {
            Status::Pairing(status::Pairing {
                method: Method::PhoneNumber(number),
                ..
            }) => Some(number.clone()),
            _ => None,
        }
    }

    fn connected_client(&self) -> Result<Arc<Client>, CommandError> {
        match (&*self.status.borrow(), &self.client) {
            (Status::Connected { .. }, Some(running)) => Ok(Arc::clone(&running.client)),
            _ => Err(CommandError::NotConnected),
        }
    }

    // Requests run beside the loop, so a slow answer from WhatsApp holds up no other command

    fn groups(&self, reply: oneshot::Sender<Result<Vec<Group>, CommandError>>) {
        let client = match self.connected_client() {
            Ok(client) => client,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        tokio::spawn(async move {
            let listed = timeout(REQUEST_LIMIT, client.groups().list_participating()).await;
            let groups = match listed {
                Ok(Ok(groups)) => Ok(groups
                    .into_iter()
                    .map(|group| Group {
                        id: group.id.to_string(),
                        name: group.subject.unwrap_or_default(),
                    })
                    .collect()),
                Ok(Err(error)) => Err(CommandError::Failed(error.into())),
                Err(_) => Err(CommandError::Failed(anyhow!(
                    "WhatsApp didn't answer in time"
                ))),
            };
            let _ = reply.send(groups);
        });
    }

    fn picture(&self, jid: Jid, reply: oneshot::Sender<Option<Image>>) {
        // Memory answers even while WhatsApp is offline
        if let Some(known) = self.pictures.cached(&jid.to_string()) {
            let _ = reply.send(known.image());
            return;
        }
        let Ok(client) = self.connected_client() else {
            let _ = reply.send(None);
            return;
        };
        let pictures = Arc::clone(&self.pictures);
        let http = Arc::clone(&self.context.http);
        tokio::spawn(async move {
            let _ = reply.send(pictures.fetch(&client, &*http, &jid).await);
        });
    }

    fn download(&self, download: Download, reply: oneshot::Sender<Result<Vec<u8>, CommandError>>) {
        let client = match self.connected_client() {
            Ok(client) => client,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        tokio::spawn(async move {
            let fetched = timeout(REQUEST_LIMIT * 2, fetch_media(&client, download))
                .await
                .unwrap_or_else(|_| Err(anyhow!("WhatsApp didn't hand the file over in time")));
            let _ = reply.send(fetched.map_err(CommandError::Failed));
        });
    }

    fn send_test_message(&self, reply: oneshot::Sender<Result<(), CommandError>>) {
        let client = match self.connected_client() {
            Ok(client) => client,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        tokio::spawn(async move {
            let sent = match client.pn() {
                Some(own) => timeout(
                    REQUEST_LIMIT,
                    client.send_text(Jid::pn(own.user), TEST_MESSAGE),
                )
                .await
                .map_err(|_| CommandError::Failed(anyhow!("WhatsApp didn't answer in time")))
                .and_then(|sent| {
                    sent.map(drop)
                        .map_err(|error| CommandError::Failed(error.into()))
                }),
                None => Err(CommandError::NotConnected),
            };
            let _ = reply.send(sent);
        });
    }

    fn send(
        &self,
        to: Recipient,
        body: String,
        extras: Extras,
        reply: oneshot::Sender<Result<(), SendFailure>>,
    ) {
        let Ok(client) = self.connected_client() else {
            let failure =
                SendFailure::for_status(&self.status.borrow()).unwrap_or(SendFailure::Offline);
            let _ = reply.send(Err(failure));
            return;
        };
        let acks = self.acks.clone();
        // What this device sends never comes back as a received message, so it's kept from here
        let kept = self.context.inbox.clone().zip(self.account_id);
        let own = match &*self.status.borrow() {
            Status::Connected { phone_number } => format!("{phone_number}@s.whatsapp.net"),
            _ => String::new(),
        };
        tokio::spawn(async move {
            let reply_to = extras.quote.as_ref().map(|quote| quote.message_id.clone());
            let sent = send_and_confirm(client, acks, to, body, extras)
                .await
                .map(|sent| {
                    if let Some((inbox, account_id)) = kept {
                        let mut body = Body::sent(own, sent.text, reply_to, sent.mentions);
                        body.kind = sent.kind;
                        body.file_name = sent.file_name;
                        body.media = sent.media;
                        body.text = body.text.filter(|text| !text.is_empty());
                        inbox.sent(account_id, &sent.chat, &sent.id, body);
                    }
                });
            let _ = reply.send(sent);
        });
    }

    fn react(
        &self,
        to: Recipient,
        target: ReactTarget,
        emoji: String,
        reply: oneshot::Sender<Result<(), SendFailure>>,
    ) {
        let Ok(client) = self.connected_client() else {
            let failure =
                SendFailure::for_status(&self.status.borrow()).unwrap_or(SendFailure::Offline);
            let _ = reply.send(Err(failure));
            return;
        };
        let acks = self.acks.clone();
        let kept = self.context.inbox.clone().zip(self.account_id);
        tokio::spawn(async move {
            let message_id = target.message_id.clone();
            let sent = react_and_confirm(&client, &acks, to, target, &emoji)
                .await
                .map(|chat| {
                    if let Some((inbox, account_id)) = kept {
                        inbox.reacted(account_id, &chat, &message_id, emoji);
                    }
                });
            let _ = reply.send(sent);
        });
    }
}

/// `body` as a text message, quoting `quote` when it has one that can be addressed
pub(super) fn text_message(
    chat: &Jid,
    body: String,
    quote: Option<Quote>,
    mentions: Vec<String>,
) -> wa::Message {
    match reply_context(chat, quote, mentions) {
        Some(context) => wa::Message::text_with_context(body, context),
        None => wa::Message::text(body),
    }
}

/// What a message quotes and whom it tags, as WhatsApp carries them; `None` for neither
fn reply_context(
    chat: &Jid,
    quote: Option<Quote>,
    mentions: Vec<String>,
) -> Option<wa::ContextInfo> {
    let mut context = quote.and_then(|quote| {
        let sender = quote.sender_jid.parse::<Jid>().ok()?;
        let quoted = wa::Message::text(quote.text.unwrap_or_default());
        Some(build_quote_context_with_info(
            quote.message_id,
            &sender,
            chat,
            chat,
            &quoted,
        ))
    });
    if !mentions.is_empty() {
        context
            .get_or_insert_with(wa::ContextInfo::default)
            .mentioned_jid = mentions;
    }
    context
}

/// A received picture or file to fetch, and the message it came in, which asking the phone for it
/// again names
pub struct Download {
    pub kind: Kind,
    pub media: MediaRef,
    pub chat: Jid,
    pub message_id: String,
    /// Who wrote it, in a group
    pub sender: Option<Jid>,
    pub from_me: bool,
}

async fn fetch_media(client: &Client, download: Download) -> anyhow::Result<Vec<u8>> {
    if download
        .media
        .file_length
        .is_some_and(|length| length > FILE_MAX as u64)
    {
        anyhow::bail!("the file is larger than 16 MB");
    }
    let limits = DownloadLimits::new(FILE_MAX as u64 + 1024, FILE_MAX as u64);
    let first = download
        .media
        .downloadable(download.kind)
        .map_err(|problem| anyhow!(problem))?;
    match client.download(&*first, limits).await {
        Ok(bytes) => return Ok(bytes),
        // A 403, 404 or 410: WhatsApp dropped the file, and the phone may upload it again
        Err(ClientDownloadError::ReferenceRejected(_)) => {}
        Err(failure) => return Err(failure.into()),
    }
    let key = download.media.key().context("the file's key is damaged")?;
    let target = MessageRef::new(
        &download.chat,
        MessageId::new(&download.message_id)?,
        download.sender.as_ref(),
        download.from_me,
    )?;
    let request = MediaReuploadRequest {
        target,
        media_key: &key,
    };
    let direct_path = match client.media_reupload().request(&request).await {
        // The phone may include the message secret; the file still opens with its media key.
        Ok(MediaRetryResult::Success {
            direct_path,
            message_secret: _,
        }) => direct_path,
        Ok(_) => return Err(FileGone::NotOnPhone.into()),
        Err(error) => return Err(FileGone::NoAnswer(error.to_string()).into()),
    };
    let mut media = download.media;
    media.direct_path = direct_path;
    let again = media
        .downloadable(download.kind)
        .map_err(|problem| anyhow!(problem))?;
    client.download(&*again, limits).await.map_err(|failure| {
        if fails_validation(&failure) {
            FileGone::Rekeyed.into()
        } else {
            anyhow::Error::from(failure)
        }
    })
}

/// Whether the bytes came but didn't open with the key held, as when the phone re-encrypted them
fn fails_validation(failure: &ClientDownloadError) -> bool {
    std::iter::successors(
        Some(failure as &(dyn std::error::Error + 'static)),
        |error| error.source(),
    )
    .any(<dyn std::error::Error>::is::<MediaDecryptionError>)
}

/// A text WhatsApp took, as it went out
struct Sent {
    chat: Jid,
    id: String,
    text: String,
    mentions: Vec<String>,
    /// Text, or what its picture or file went as
    kind: Kind,
    file_name: Option<String>,
    media: Option<Box<MediaRef>>,
}

/// The body and mentions in the form the chat knows the people tagged by
async fn tagged(
    client: &Client,
    chat: &Jid,
    body: String,
    numbers: Vec<String>,
) -> (String, Vec<String>) {
    if numbers.is_empty() {
        return (body, Vec::new());
    }
    let mut lids = HashMap::new();
    if chat.server == Server::Group {
        let asked = timeout(REQUEST_LIMIT, client.groups().fetch_metadata(chat)).await;
        // Without the members, a tag by number still reaches the person
        if let Ok(Ok(mut group)) = asked
            && group.addressing_mode == AddressingMode::Lid
        {
            client
                .groups()
                .resolve_participant_addresses(&mut group)
                .await;
            lids = tags::lids_of(&group.participants);
        }
    }
    tags::retag(body, numbers, &lids)
}

async fn send_and_confirm(
    client: Arc<Client>,
    acks: Acks,
    to: Recipient,
    body: String,
    extras: Extras,
) -> Result<Sent, SendFailure> {
    let jid = match to {
        Recipient::Number(number) => registered(&client, number, false).await?,
        Recipient::ExactNumber(number) => registered(&client, number, true).await?,
        Recipient::Group(id) => id.parse::<Jid>().map_err(|_| SendFailure::Failed)?,
    };

    // Before the acknowledgement is awaited, so a failed upload leaves nothing waiting for one
    let uploaded = match extras.file {
        Some(file) => {
            let upload = timeout(
                UPLOAD_LIMIT,
                client.upload(
                    file.data.clone(),
                    file.kind.media_type(),
                    UploadOptions::new(),
                ),
            )
            .await
            .map_err(|_| SendFailure::Unreachable)?
            .map_err(|_| SendFailure::Unreachable)?;
            Some((file, upload))
        }
        None => None,
    };

    let (text, mentions) = tagged(&client, &jid, body, extras.mentions).await;
    let kind = uploaded
        .as_ref()
        .map_or(Kind::Text, |(file, _)| file.kind.into());
    // Only a document carries its name to WhatsApp
    let file_name = uploaded
        .as_ref()
        .filter(|(file, _)| file.kind == FileKind::Document)
        .and_then(|(file, _)| file.file_name.clone());
    let message = match uploaded {
        Some((file, upload)) => {
            let context = reply_context(&jid, extras.quote, mentions.clone());
            file_message(&file, upload, Some(text.clone()), context)
        }
        None => text_message(&jid, text.clone(), extras.quote, mentions.clone()),
    };
    let media = MediaRef::of(&message).map(Box::new);
    let id = confirmed(&client, &acks, &jid, message).await?;
    Ok(Sent {
        chat: jid,
        id,
        text,
        mentions,
        kind,
        file_name,
        media,
    })
}

/// Sends `message` and waits for WhatsApp to acknowledge it, giving its id
async fn confirmed(
    client: &Client,
    acks: &Acks,
    jid: &Jid,
    message: wa::Message,
) -> Result<String, SendFailure> {
    // Set up before sending, since the acknowledgement can beat `send`'s return
    let id = client.generate_message_id();
    let acknowledged = acks.expect(id.as_str());
    let key = id.as_str().to_owned();
    let request =
        SendRequest::new(jid, message).with_options(SendOptions::default().with_message_id(id));
    let outcome = timeout(SEND_LIMIT, async {
        client.send(request).await?;
        Ok::<_, SendFailure>(acknowledged.await)
    })
    .await;
    acks.forget(&key);
    match outcome {
        Ok(Ok(Ok(None))) => Ok(key),
        Ok(Ok(Ok(Some(code)))) => Err(SendFailure::Rejected(code)),
        Ok(Err(failure)) => Err(failure),
        Ok(Ok(Err(_))) | Err(_) => Err(SendFailure::Unconfirmed),
    }
}

/// Reacts to `target` in the chat `to` names, giving that chat
async fn react_and_confirm(
    client: &Client,
    acks: &Acks,
    to: Recipient,
    target: ReactTarget,
    emoji: &str,
) -> Result<Jid, SendFailure> {
    let jid = match to {
        Recipient::Number(number) => registered(client, number, false).await?,
        Recipient::ExactNumber(number) => registered(client, number, true).await?,
        Recipient::Group(id) => id.parse::<Jid>().map_err(|_| SendFailure::Failed)?,
    };
    let mut key = wa::MessageKey::default();
    key.remote_jid = Some(jid.to_string());
    key.from_me = Some(target.from_me);
    key.id = Some(target.message_id.clone());
    if jid.server == Server::Group {
        let routing = timeout(REQUEST_LIMIT, client.groups().routing_info(&jid))
            .await
            .map_err(|_| SendFailure::Unreachable)?
            .map_err(|_| SendFailure::Unreachable)?;
        // A community's announcement group takes only reactions sealed with the message's own
        // secret, which the library holds; it picks the id, so no acknowledgement is waited for
        if routing.is_community_announce == Some(true) {
            let id = MessageId::new(&target.message_id).map_err(|_| SendFailure::Failed)?;
            let sender = target.sender_jid.parse::<Jid>().ok();
            let reference = MessageRef::new(&jid, id, sender.as_ref(), target.from_me)
                .map_err(|_| SendFailure::Failed)?;
            timeout(SEND_LIMIT, client.send_reaction(&reference, emoji))
                .await
                .map_err(|_| SendFailure::Unconfirmed)??;
            return Ok(jid);
        }
        // A group names whose message it is, the owner's in the form the group addresses them by
        key.participant = if target.from_me {
            let own = match routing.addressing_mode {
                AddressingMode::Lid => client.lid(),
                AddressingMode::Pn => client.pn(),
            };
            Some(own.ok_or(SendFailure::Failed)?.to_non_ad().to_string())
        } else {
            Some(target.sender_jid)
        };
    }
    let message = build_reaction_message(key, emoji, Utc::now().timestamp_millis());
    confirmed(client, acks, &jid, message).await?;
    Ok(jid)
}

/// The address WhatsApp has for `number`. Without this check a send to a number that isn't on
/// WhatsApp looks like it worked. WhatsApp may answer with another number for the same person (a
/// country's old and new numbering); `exact` refuses that.
async fn registered(client: &Client, number: String, exact: bool) -> Result<Jid, SendFailure> {
    let asked = [Jid::pn(number.clone())];
    let answers = timeout(REQUEST_LIMIT, client.contacts().is_on_whatsapp(&asked))
        .await
        .map_err(|_| SendFailure::Unreachable)?
        .map_err(|_| SendFailure::Unreachable)?;
    let answer = answers
        .into_iter()
        .find(|answer| answer.is_registered)
        .ok_or(SendFailure::NotOnWhatsApp)?;
    if exact {
        same_number(&number, &answer.jid, answer.pn_jid.as_ref())?;
    }
    Ok(answer.jid)
}

/// Refuses an answer naming another number than `number`. One that names none (an account
/// known only by its LID) passes, as nothing shows it's another person.
fn same_number(number: &str, jid: &Jid, pn_jid: Option<&Jid>) -> Result<(), SendFailure> {
    let known = if jid.is_pn() { Some(jid) } else { pn_jid };
    match known {
        Some(known) if known.user != number => Err(SendFailure::OtherNumber),
        _ => Ok(()),
    }
}

async fn pulse_presence(client: Arc<Client>, first_in: Duration) {
    // A pulse cut short by a stop or a crash would leave the account shown online
    let _ = client.presence().set_unavailable().await;
    let mut wait = first_in;
    loop {
        tokio::time::sleep(wait).await;
        if client.presence().set_available().await.is_ok() {
            tokio::time::sleep(PRESENCE_PULSE).await;
        }
        let _ = client.presence().set_unavailable().await;
        wait = PRESENCE_EVERY;
    }
}

fn next_keepalive() -> DateTime<Utc> {
    Utc::now() + TimeDelta::from_std(KEEPALIVE_EVERY).unwrap_or_default()
}

async fn finished(client: &mut Option<Running>) {
    match client {
        Some(running) => {
            let _ = (&mut running.handle).await;
        }
        None => std::future::pending().await,
    }
}

async fn at(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// What the device tells the phone when it links. Only an owner keeping history has it ask for the
/// phone's full history, as WhatsApp's Windows app does; it takes that app's whole row of
/// settings, since a browser asking for full history is a shape no real client has.
fn device_props(history: History) -> DevicePropsOverride {
    let props = DevicePropsOverride::new().with_os(DEVICE_NAME);
    let days = match history {
        History::Off => return props.with_platform_type(wa::device_props::PlatformType::CHROME),
        History::Days(days) => days.min(FULL_SYNC_DAYS_MAX),
        History::All => FULL_SYNC_DAYS_MAX,
    };
    let mut config = default_history_sync_config();
    config.full_sync_days_limit = Some(days);
    config.on_demand_ready = Some(true);
    config.complete_on_demand_ready = Some(true);
    props
        .with_platform_type(wa::device_props::PlatformType::UWP)
        .with_require_full_sync(true)
        .with_history_sync_config(config)
}

fn pair_code_options(number: &str) -> PairCodeOptions {
    PairCodeOptions {
        phone_number: number.to_owned(),
        ..Default::default()
    }
}

/// The library's event as `next` sees it, or `None` for one it doesn't care about
fn translate(event: &LibraryEvent) -> Option<Event> {
    let now = Utc::now();
    let code = |value: &str, valid_for: Duration| Code {
        value: value.to_owned(),
        expires_at: now + TimeDelta::from_std(valid_for).unwrap_or_default(),
    };
    Some(match event {
        LibraryEvent::PairingQrCode(qr) => Event::QrCode(code(&qr.code, qr.timeout)),
        LibraryEvent::PairingCode(pair) => Event::PairCode(code(&pair.code, pair.timeout)),
        LibraryEvent::PairingCodeRefresh(_) => Event::PairCodeExpired,
        LibraryEvent::PairingCodeError(_) | LibraryEvent::PairError(_) => Event::PairFailed,
        LibraryEvent::PairingQrCodesExhausted(_) => Event::QrCodesExhausted,
        LibraryEvent::PairSuccess(paired) => Event::Paired {
            phone_number: paired.id.user.to_string(),
        },
        LibraryEvent::Connected(_) => Event::Connected,
        LibraryEvent::Disconnected(_) => Event::Disconnected,
        LibraryEvent::LoggedOut(_) => Event::LoggedOut,
        LibraryEvent::StreamReplaced(_) => Event::Replaced,
        LibraryEvent::TemporaryBan(ban) => Event::TemporaryBan {
            until: now + ban.expire,
        },
        LibraryEvent::ClientOutdated(_) => Event::Outdated,
        LibraryEvent::ConnectFailure(failure) => Event::ConnectFailed {
            retrying: failure.reason.should_reconnect(),
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_that_doesnt_open_is_told_apart_from_an_unreachable_host() {
        use whatsapp_rust::{download::DownloadCause, wacore::error::BoxedErrorSource};

        let rekeyed = ClientDownloadError::HostsUnreachable(BoxedErrorSource::new(
            DownloadCause::Decryption(MediaDecryptionError::InvalidMac),
        ));
        assert!(fails_validation(&rekeyed));
        let offline = ClientDownloadError::HostsUnreachable(BoxedErrorSource::new(
            DownloadCause::Io(std::io::Error::other("connection reset")),
        ));
        assert!(!fails_validation(&offline));
    }

    #[test]
    fn an_exact_send_refuses_another_number_for_the_same_person() {
        let asked = "5511912345678";
        assert!(same_number(asked, &Jid::pn(asked), None).is_ok());

        let other = same_number(asked, &Jid::pn("551112345678"), None).unwrap_err();
        assert!(matches!(other, SendFailure::OtherNumber));
        assert!(!other.can_retry());
        assert!(!other.to_string().chars().any(|c| c.is_ascii_digit()));

        let lid = Jid::lid("100000001");
        assert!(same_number(asked, &lid, Some(&Jid::pn(asked))).is_ok());
        assert!(same_number(asked, &lid, Some(&Jid::pn("551112345678"))).is_err());
        assert!(same_number(asked, &lid, None).is_ok());
    }
}
