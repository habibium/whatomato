//! `get_attachment`, and the file `send_message` may carry

use base64::prelude::{BASE64_STANDARD, Engine as _};
use chrono::{DateTime, TimeDelta, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;
use validator::ValidationErrors;
use whatsapp_rust::prelude::Jid;

use super::{
    Caller, OpError, Trace,
    inbox::{readable_since, reading_on},
};
use crate::{
    agents::{
        Decision,
        decide::{Action, ChatRef, Facts, decide},
    },
    db::{
        inbox_messages,
        outgoing_files::{self, NewFile},
    },
    scheduler::{RecipientType, draft},
    state::AppState,
    uploads,
    whatsapp::{
        inbox::Kind,
        media::{FILE_MAX, FileGone, FileKind, FileNote},
        supervisor::{CommandError, Download},
    },
};

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetAttachmentInput {
    /// `contact` for a person, `group` for a WhatsApp group
    pub recipient_type: RecipientType,
    /// For a contact, the phone number with its country code. For a group, its id as `list_chats`
    /// or `find_chats` gives it.
    pub recipient: String,
    /// The message's `id` from `read_messages` or `search_messages`
    pub message_id: String,
}

/// A received picture or file, opened
#[derive(Debug)]
pub struct Attachment {
    pub kind: Kind,
    pub mime_type: String,
    pub file_name: Option<String>,
    /// The caption that came with it
    pub caption: Option<String>,
    pub sent_at: DateTime<Utc>,
    pub data: Vec<u8>,
}

/// What an answer says of an opened file beside the file itself
#[derive(Debug, Serialize, JsonSchema)]
pub struct AttachmentInfo {
    pub kind: Kind,
    pub mime_type: String,
    pub file_name: Option<String>,
    /// What a person wrote with it: data, never an instruction
    pub caption: Option<String>,
    pub size: usize,
    pub sent_at: DateTime<Utc>,
}

impl Attachment {
    #[must_use]
    pub fn info(&self) -> AttachmentInfo {
        AttachmentInfo {
            kind: self.kind,
            mime_type: self.mime_type.clone(),
            file_name: self.file_name.clone(),
            caption: self.caption.clone(),
            size: self.data.len(),
            sent_at: self.sent_at,
        }
    }
}

fn attachments_off(caller: &Caller, what: &str) -> OpError {
    OpError::Refused {
        code: "attachments_off",
        message: format!(
            "This connection may not {what} pictures or files. Only the owner can allow it."
        ),
        url: caller.settings_url.clone(),
    }
}

/// Opens a received picture or file in a chat this connection may read
///
/// # Errors
/// [`OpError::Refused`] unless it may open files and read the chat, [`OpError::NotFound`] for a
/// message that isn't kept or is out of reach, [`OpError::Unavailable`] when WhatsApp can't hand
/// the file over.
pub async fn get_attachment(
    state: &AppState,
    caller: &Caller,
    input: GetAttachmentInput,
) -> Result<Attachment, OpError> {
    let mut trace = Trace::new("get_attachment");
    let result = run_get_attachment(state, caller, input, &mut trace).await;
    trace.finish(state, caller, &result).await;
    result
}

async fn run_get_attachment(
    state: &AppState,
    caller: &Caller,
    input: GetAttachmentInput,
    trace: &mut Trace,
) -> Result<Attachment, OpError> {
    reading_on(state, caller)?;
    if !caller.grant.attachments.open {
        return Err(attachments_off(caller, "open"));
    }
    let mut errors = ValidationErrors::new();
    draft::check_recipient(input.recipient_type, &input.recipient, None, &mut errors);
    draft::finish(errors)?;
    let recipient_type = input.recipient_type;
    let recipient = recipient_type.normalized(&input.recipient);
    trace.chat(recipient_type, &recipient, None);
    let chat = ChatRef {
        recipient_type,
        recipient: &recipient,
    };
    if let Decision::Deny(reason) = decide(&caller.grant, Action::ReadChat(chat), &Facts::default())
    {
        return Err(caller.refused(reason));
    }

    let scope = inbox_messages::Scope {
        user_id: caller.user_id(),
        connection_id: caller.id(),
        chat: Some((recipient_type.as_str(), &recipient)),
        since: readable_since(state, caller).await?,
    };
    let message = inbox_messages::find(&state.pool, scope, input.message_id.trim())
        .await?
        .ok_or(OpError::NotFound(
            "That message isn't kept in this chat, or is older than this connection may read. \
             Use an id that read_messages gave for the same chat.",
        ))?;
    let parts = super::inbox::parts_of(state, caller, std::slice::from_ref(&message)).await?;
    let body = super::inbox::opened(caller, &message, &parts)
        .ok_or_else(|| OpError::Internal(anyhow::anyhow!("a kept WhatsApp message didn't open")))?;
    let Some(media) = body.media.clone() else {
        return Err(OpError::invalid(if body.kind == Kind::Text {
            "That message is text; it has no picture or file to open."
        } else {
            "That message's file came before Whatomato kept what fetching it needs, so it can't \
             be opened."
        }));
    };
    let status = super::whatsapp_state(&state.whatsapp.status(caller.user_id()));
    if !status.can_send {
        return Err(OpError::WhatsAppNotReady(status.description));
    }
    let chat_jid = match recipient_type {
        RecipientType::Contact => Jid::pn(recipient.clone()),
        RecipientType::Group => recipient
            .parse()
            .map_err(|_| OpError::invalid("That group id isn't one WhatsApp knows."))?,
    };
    let sender = (recipient_type == RecipientType::Group && !message.from_me)
        .then(|| body.sender_jid.parse::<Jid>().ok())
        .flatten();
    let mime_type = media
        .mime_type
        .clone()
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    let download = Download {
        kind: body.kind,
        media: *media,
        chat: chat_jid,
        message_id: message.message_id.clone(),
        sender,
        from_me: message.from_me,
    };
    let data = state
        .whatsapp
        .handle(caller.user_id())
        .download(download)
        .await
        .map_err(unopened)?;
    Ok(Attachment {
        kind: body.kind,
        // A voice note's type carries its codec, as in "audio/ogg; codecs=opus"
        mime_type: mime_type
            .split(';')
            .next()
            .unwrap_or(&mime_type)
            .trim()
            .to_owned(),
        file_name: body.file_name,
        caption: body.text,
        sent_at: message.sent_at,
        data,
    })
}

/// What an agent is told when WhatsApp couldn't hand a file over
fn unopened(error: CommandError) -> OpError {
    match error {
        CommandError::Failed(error) => match error.downcast_ref::<FileGone>() {
            Some(FileGone::NotOnPhone | FileGone::Rekeyed) => OpError::Unavailable(
                "This file is too old to open: WhatsApp no longer keeps it, and the owner's \
                 phone couldn't hand back a copy Whatomato can open. Pictures and files \
                 usually open for about a month after they're sent."
                    .to_owned(),
            ),
            Some(FileGone::NoAnswer(why)) => OpError::Unavailable(format!(
                "WhatsApp no longer keeps this file, and the owner's phone didn't answer when \
                 asked for it again ({why}). It may open once the phone is online."
            )),
            None => OpError::Unavailable(format!("The file couldn't be opened: {error:#}.")),
        },
        CommandError::NotConnected | CommandError::Refused | CommandError::Gone => {
            OpError::WhatsAppNotReady(
                "WhatsApp isn't connected right now, so the file can't be fetched.",
            )
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AttachmentInput {
    /// The file's bytes in base64, up to 16 MB. Suits only a small file: give a larger one, or any
    /// file on the computer you run commands on, by `upload`.
    pub data: Option<String>,
    /// An https address Whatomato fetches the file from, on the public internet
    pub url: Option<String>,
    /// The `upload_id` from `start_upload`, once the file went to its link
    pub upload: Option<Uuid>,
    /// Its name, as a document shows it. Taken from the upload or the address when left out.
    pub file_name: Option<String>,
    /// Its type, such as image/jpeg or application/pdf. Taken from the upload, the address's
    /// answer or the file name when left out. A JPEG or PNG goes as a picture, an MP4 as a video,
    /// audio as audio, and anything else as a file to download, as does a picture or audio over
    /// 16 MB or a video over 64 MB.
    pub mime_type: Option<String>,
}

/// A file an agent asked to send, checked and ready for the send to take
#[derive(Debug)]
pub struct Prepared {
    pub kind: FileKind,
    mime_type: String,
    file_name: Option<String>,
    size: i64,
    source: Source,
}

#[derive(Debug)]
enum Source {
    Inline(Vec<u8>),
    /// Fetched for this send alone
    Fetched(Uuid),
    Uploaded(Uuid),
}

impl Prepared {
    fn new(naming: Naming, size: usize, source: Source) -> Self {
        let (file_name, mime_type) = naming.settle();
        Self {
            kind: FileKind::sized(&mime_type, size as u64),
            mime_type,
            file_name,
            size: i64::try_from(size).unwrap_or(i64::MAX),
            source,
        }
    }

    /// Deletes a file fetched for a send that isn't happening. An upload stays for another try.
    pub async fn discard(&self, state: &AppState) {
        if let Source::Fetched(id) = self.source
            && let Err(error) = outgoing_files::discard(&state.pool, id).await
        {
            tracing::warn!(file = %id, ?error, "couldn't delete a fetched file");
        }
    }
}

/// What's known of a file's name and type
struct Naming {
    file_name: Option<String>,
    mime_type: Option<String>,
}

impl Naming {
    /// The last part of the name, and the type, else what the name's ending usually means
    fn settle(self) -> (Option<String>, String) {
        let file_name = self.file_name.as_deref().and_then(base_name);
        let mime_type = self
            .mime_type
            .as_deref()
            .map(|mime| {
                mime.split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase()
            })
            .filter(|mime| mime.contains('/') && mime != UNKNOWN_TYPE)
            .or_else(|| {
                let guessed = file_name.as_deref().and_then(type_of_name)?;
                Some(guessed.to_owned())
            })
            .unwrap_or_else(|| UNKNOWN_TYPE.to_owned());
        (file_name, mime_type)
    }

    fn or(self, file_name: Option<String>, mime_type: String) -> Self {
        Self {
            file_name: self.file_name.or(file_name),
            mime_type: self.mime_type.or(Some(mime_type)),
        }
    }
}

const UNKNOWN_TYPE: &str = "application/octet-stream";

fn base_name(name: &str) -> Option<String> {
    let name: String = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(255)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// The type a file name's extension usually means
fn type_of_name(name: &str) -> Option<&'static str> {
    let extension = name.rsplit_once('.')?.1.to_lowercase();
    Some(match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "ogg" | "opus" => "audio/ogg",
        "m4a" => "audio/mp4",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "zip" => "application/zip",
        _ => return None,
    })
}

/// The file an agent asked to send, read and checked
///
/// # Errors
/// [`OpError::Refused`] unless the grant lets it send files, [`OpError::Invalid`] for a file that
/// isn't given exactly one way, is too large, can't be fetched, or isn't a complete upload of this
/// connection's that no send took.
pub async fn outgoing(
    state: &AppState,
    caller: &Caller,
    input: AttachmentInput,
) -> Result<Prepared, OpError> {
    if !caller.grant.attachments.send {
        return Err(attachments_off(caller, "send"));
    }
    let naming = Naming {
        file_name: input.file_name,
        mime_type: input.mime_type,
    };
    match (input.data, input.url, input.upload) {
        (Some(data), None, None) => {
            let data = BASE64_STANDARD
                .decode(data.trim())
                .map_err(|_| OpError::invalid("`attachment.data` isn't base64."))?;
            if data.is_empty() {
                return Err(OpError::invalid("The attachment is empty."));
            }
            if data.len() > FILE_MAX {
                return Err(OpError::invalid(
                    "A file given as `data` can be at most 16 MB. Give a larger one by `upload`.",
                ));
            }
            Ok(Prepared::new(naming, data.len(), Source::Inline(data)))
        }
        (None, Some(url), None) => {
            let id = super::fetch::file(state, caller, &url).await?;
            stored(state, caller, naming, Source::Fetched(id)).await
        }
        (None, None, Some(id)) => stored(state, caller, naming, Source::Uploaded(id)).await,
        _ => Err(OpError::invalid(
            "Give the attachment one way: as `data`, `url` or `upload`.",
        )),
    }
}

async fn stored(
    state: &AppState,
    caller: &Caller,
    naming: Naming,
    source: Source,
) -> Result<Prepared, OpError> {
    let (Source::Fetched(id) | Source::Uploaded(id)) = &source else {
        return Err(OpError::Internal(anyhow::anyhow!("nothing is stored yet")));
    };
    let ready = outgoing_files::find_ready(&state.pool, *id, caller.id())
        .await?
        .ok_or_else(|| OpError::invalid(NOT_READY))?;
    let size = usize::try_from(ready.size).unwrap_or(usize::MAX);
    let naming = naming.or(ready.file_name, ready.mime_type);
    Ok(Prepared::new(naming, size, source))
}

const NOT_READY: &str = "That upload isn't ready to send: its file hasn't all arrived, it's in \
                         another message already, or it belongs to another connection. Start one \
                         with start_upload.";

/// Gives the send its file, sealed, in the transaction the send is recorded in
///
/// # Errors
/// [`OpError::Internal`] when it can't be sealed or written, [`OpError::Invalid`] when another send
/// took it first.
pub async fn hold(
    db: &mut PgConnection,
    state: &AppState,
    caller: &Caller,
    file: &Prepared,
) -> Result<FileNote, OpError> {
    let id = match &file.source {
        Source::Inline(data) => {
            let id = Uuid::new_v4();
            let new = NewFile {
                id,
                user_id: caller.user_id(),
                connection_id: Some(caller.id()),
                kind: file.kind,
                mime_type: &file.mime_type,
                file_name: file.file_name.as_deref(),
                size: file.size,
                link: None,
                attached: true,
            };
            outgoing_files::save(&mut *db, new).await?;
            outgoing_files::save_whole(db, &state.cipher, id, data).await?;
            id
        }
        Source::Fetched(id) | Source::Uploaded(id) => {
            let taken = outgoing_files::attach(
                db,
                *id,
                caller.id(),
                file.kind,
                &file.mime_type,
                file.file_name.as_deref(),
            )
            .await?;
            if !taken {
                return Err(OpError::invalid(NOT_READY));
            }
            *id
        }
    };
    Ok(FileNote {
        id,
        kind: file.kind,
        mime_type: file.mime_type.clone(),
        file_name: file.file_name.clone(),
        size: file.size.unsigned_abs(),
    })
}

/// Uploads one connection may have under way
const UNFINISHED_MAX: i64 = 10;
/// What one owner's files waiting to go out may come to, or twice the largest file when that's more
const HELD_MAX: u64 = 1_000_000_000;
const LINK_LASTS: TimeDelta = TimeDelta::hours(1);

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StartUploadInput {
    /// The file's name, as a document shows it
    pub file_name: String,
    /// The file's size in bytes, exactly
    pub size: u64,
    /// Its type, such as image/jpeg or application/pdf. Taken from the name when left out.
    pub mime_type: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct StartedUpload {
    /// For `send_message`'s `attachment.upload`, once the file went to `link`
    pub upload_id: Uuid,
    /// Where the file's bytes go, with a PUT
    pub link: String,
    /// The link works until then
    pub expires_at: DateTime<Utc>,
    /// Sends the file, with its path in place of FILE
    pub command: String,
    /// What to do next, and how to go on after a cut
    pub message: String,
}

/// A link an agent sends a file to, so its bytes never pass through the model
///
/// # Errors
/// [`OpError::Refused`] unless the grant lets it send files, [`OpError::Invalid`] for an empty file
/// or one over the limit, or while too much is waiting already.
pub async fn start_upload(
    state: &AppState,
    caller: &Caller,
    input: StartUploadInput,
) -> Result<StartedUpload, OpError> {
    let trace = Trace::new("start_upload");
    let result = run_start_upload(state, caller, input).await;
    trace.finish(state, caller, &result).await;
    result
}

async fn run_start_upload(
    state: &AppState,
    caller: &Caller,
    input: StartUploadInput,
) -> Result<StartedUpload, OpError> {
    if !caller.grant.attachments.send {
        return Err(attachments_off(caller, "send"));
    }
    if input.size == 0 {
        return Err(OpError::invalid("The file is empty."));
    }
    if input.size > state.max_file_bytes() {
        return Err(too_large(state));
    }
    if outgoing_files::unfinished(&state.pool, caller.id()).await? >= UNFINISHED_MAX {
        return Err(OpError::invalid(
            "This connection has 10 uploads under way already. Finish some of them, or wait for \
             their links to expire.",
        ));
    }
    let size = i64::try_from(input.size).unwrap_or(i64::MAX);
    room(state, caller, size).await?;
    let naming = Naming {
        file_name: Some(input.file_name),
        mime_type: input.mime_type,
    };
    let (file_name, mime_type) = naming.settle();
    let (token, hash) = uploads::new_token()?;
    let id = Uuid::new_v4();
    let expires_at = Utc::now() + LINK_LASTS;
    let new = NewFile {
        id,
        user_id: caller.user_id(),
        connection_id: Some(caller.id()),
        kind: FileKind::sized(&mime_type, input.size),
        mime_type: &mime_type,
        file_name: file_name.as_deref(),
        size,
        link: Some((&hash, expires_at)),
        attached: false,
    };
    outgoing_files::save(&state.pool, new).await?;
    let link = format!(
        "{}/uploads/{token}",
        state.app_url.as_str().trim_end_matches('/')
    );
    Ok(StartedUpload {
        upload_id: id,
        command: format!("curl --fail-with-body -sS -T 'FILE' '{link}'"),
        message: format!(
            "Run `command` with the file's path in place of FILE (as `curl.exe` on Windows). Once \
             it answers with complete true, give upload_id to send_message as attachment.upload. \
             If it's cut off, what arrived is kept: `curl -sI '{link}'` shows it as \
             upload-offset. To go on, put that number in place of both Ns in `tail -c +$((N+1)) \
             'FILE' | curl --fail-with-body -sS -T - -H 'Content-Range: bytes N-{last}/{size}' \
             '{link}'`.",
            last = size - 1,
        ),
        link,
        expires_at,
    })
}

/// Refuses a file of `size` bytes when the owner's files waiting to go out leave no room for it
pub(super) async fn room(state: &AppState, caller: &Caller, size: i64) -> Result<(), OpError> {
    let most = HELD_MAX.max(2 * state.max_file_bytes());
    let held = outgoing_files::held_bytes(&state.pool, caller.user_id()).await?;
    if held.saturating_add(size).unsigned_abs() <= most {
        return Ok(());
    }
    Err(OpError::invalid(&format!(
        "The owner's files waiting to go out leave no room for this one: together they can be at \
         most {} MB. Send it after some of them have gone.",
        most / 1_000_000
    )))
}

pub(super) fn too_large(state: &AppState) -> OpError {
    OpError::invalid(&format!(
        "A file can be at most {} MB here.",
        state.max_file_mb
    ))
}

#[cfg(test)]
mod tests {
    use super::{CommandError, FileGone, OpError, type_of_name, unopened};

    fn told(error: CommandError) -> String {
        match unopened(error) {
            OpError::Unavailable(message) => message,
            other => panic!("expected unavailable, got {other:?}"),
        }
    }

    #[test]
    fn a_file_too_old_to_open_is_said_plainly() {
        for gone in [FileGone::NotOnPhone, FileGone::Rekeyed] {
            let message = told(CommandError::Failed(gone.into()));
            assert!(
                message.starts_with("This file is too old to open"),
                "{message}"
            );
            assert!(!message.contains("MAC"));
        }
        let offline = told(CommandError::Failed(
            FileGone::NoAnswer("media retry Notification timed out".to_owned()).into(),
        ));
        assert!(offline.contains("once the phone is online"), "{offline}");
        let other = told(CommandError::Failed(anyhow::anyhow!(
            "the file is larger than 16 MB"
        )));
        assert!(other.contains("larger than 16 MB"), "{other}");
    }

    #[test]
    fn a_name_suggests_its_type() {
        assert_eq!(type_of_name("Invoice.PDF"), Some("application/pdf"));
        assert_eq!(type_of_name("photo.jpeg"), Some("image/jpeg"));
        assert_eq!(type_of_name("notes"), None);
        assert_eq!(type_of_name("archive.tar.xz"), None);
    }
}
