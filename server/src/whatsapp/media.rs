//! Pictures and files an agent sends, sealed at rest. Fetching a received file, and the message
//! that carries one out, live in whatsapp-core.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
pub use whatsapp_core::media::{
    FILE_MAX, FileGone, FileKind, MediaRef, OutgoingFile, file_message,
};

use crate::crypto::Cipher;

/// What a send's picture or file is, for the owner's pages and the approval it waits in
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FileNote {
    pub id: Uuid,
    pub kind: FileKind,
    pub mime_type: String,
    #[schema(required = true)]
    pub file_name: Option<String>,
    pub size: u64,
}

fn file_context(id: Uuid) -> Vec<u8> {
    [b"outgoing:".as_slice(), id.as_bytes()].concat()
}

/// # Errors
/// The system random number generator failed.
pub fn seal_file(cipher: &Cipher, id: Uuid, data: &[u8]) -> anyhow::Result<Vec<u8>> {
    cipher.encrypt(data, &file_context(id))
}

/// # Errors
/// The data didn't open: another key, another file, or altered.
pub fn open_file(cipher: &Cipher, id: Uuid, sealed: &[u8]) -> anyhow::Result<Vec<u8>> {
    Ok(cipher.decrypt(sealed, &file_context(id))?.to_vec())
}
