//! Pictures and files an agent sends, sealed at rest. Fetching a received file, and the message
//! that carries one out, live in whatsapp-core.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
pub use whatsapp_core::media::{
    FILE_MAX, FileData, FileGone, FileKind, MediaRef, OutgoingFile, UploadedFile, file_message,
};

use crate::crypto::Cipher;

/// How much of a file each of its parts holds, but for the last. A database connection keeps a
/// buffer as large as the largest part it carried, so this bounds the memory files take.
pub const PART_SIZE: usize = 1024 * 1024;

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

fn part_context(id: Uuid, part: i32) -> Vec<u8> {
    [
        b"outgoing-part:".as_slice(),
        id.as_bytes(),
        &part.to_be_bytes(),
    ]
    .concat()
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

/// Seals one part, so that it opens only as that part of that file
///
/// # Errors
/// The system random number generator failed.
pub fn seal_part(cipher: &Cipher, id: Uuid, part: i32, data: &[u8]) -> anyhow::Result<Vec<u8>> {
    cipher.encrypt(data, &part_context(id, part))
}

/// # Errors
/// The data didn't open: another key, another file, another part, or altered.
pub fn open_part(cipher: &Cipher, id: Uuid, part: i32, sealed: &[u8]) -> anyhow::Result<Vec<u8>> {
    Ok(cipher.decrypt(sealed, &part_context(id, part))?.to_vec())
}

/// How many parts a file of `size` bytes is kept in
#[must_use]
pub fn part_count(size: i64) -> i32 {
    let parts = size.unsigned_abs().div_ceil(PART_SIZE as u64);
    i32::try_from(parts).unwrap_or(i32::MAX)
}

/// How many bytes part `part` of a file of `size` holds: [`PART_SIZE`], or what's left for the last
#[must_use]
pub fn part_len(size: i64, part: i32) -> usize {
    let before = u64::from(part.unsigned_abs()) * PART_SIZE as u64;
    let left = size.unsigned_abs().saturating_sub(before);
    usize::try_from(left).map_or(PART_SIZE, |left| left.min(PART_SIZE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_splits_into_whole_parts_and_a_rest() {
        let part = i64::try_from(PART_SIZE).unwrap();
        assert_eq!(part_count(1), 1);
        assert_eq!(part_count(part), 1);
        assert_eq!(part_count(part + 1), 2);
        assert_eq!(part_len(part + 1, 0), PART_SIZE);
        assert_eq!(part_len(part + 1, 1), 1);
        assert_eq!(part_len(part, 1), 0);
        assert_eq!(part_count(2_000_000_000), 1908);
    }

    #[test]
    fn a_part_opens_only_in_its_own_place() {
        let cipher = Cipher::new(&[7; 32]);
        let id = Uuid::new_v4();
        let sealed = seal_part(&cipher, id, 1, b"second").unwrap();
        assert_eq!(open_part(&cipher, id, 1, &sealed).unwrap(), b"second");
        assert!(open_part(&cipher, id, 0, &sealed).is_err());
        assert!(open_part(&cipher, Uuid::new_v4(), 1, &sealed).is_err());
    }
}
