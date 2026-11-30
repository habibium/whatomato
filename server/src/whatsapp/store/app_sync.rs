use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use whatsapp_rust::wacore::{
    appstate::{hash::HashState, processor::AppStateMutationMAC, schemas::WAPatchName},
    store::{
        error::{Result, StoreError},
        traits::{AppStateSyncKey, AppSyncStore},
    },
    types::labels::{
        ChatLabel, ChatLabelsView, LabelCommit, LabelMutationOp, build_chat_labels_view,
    },
};

use super::{PgStore, composite, db, decode, encode};

const SYNC_KEYS: &str = "app_state_keys";
const VERSIONS: &str = "app_state_versions";
const LABELS: &str = "chat_labels";
/// A label's own row. A membership row carries the chat JID instead.
const LABEL_ROW: &str = "";

#[async_trait]
impl AppSyncStore for PgStore {
    async fn get_sync_key(&self, key_id: &[u8]) -> Result<Option<AppStateSyncKey>> {
        // Behind the write lock: a key reported missing while its write is queued would leave the
        // phone's key share unanswered
        let _order = self.writes.lock().await;
        let sealed = sqlx::query_scalar!(
            "SELECT key FROM whatsapp_app_state_keys WHERE account_id = $1 AND key_id = $2",
            self.account_id,
            key_id,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;

        sealed
            .map(|sealed| decode(&self.open(SYNC_KEYS, key_id, &sealed)?))
            .transpose()
    }

    async fn set_sync_key(&self, key_id: &[u8], key: AppStateSyncKey) -> Result<()> {
        let sealed = self.seal(SYNC_KEYS, key_id, &encode(&key)?)?;
        let _order = self.writes.lock().await;
        sqlx::query!(
            "INSERT INTO whatsapp_app_state_keys (account_id, key_id, key) VALUES ($1, $2, $3) \
             ON CONFLICT (account_id, key_id) DO UPDATE SET key = EXCLUDED.key, stored = EXCLUDED.stored",
            self.account_id,
            key_id,
            sealed,
        )
        .execute(&self.pool)
        .await
        .map_err(db)?;

        Ok(())
    }

    async fn get_version(&self, name: &str) -> Result<Option<HashState>> {
        let sealed = sqlx::query_scalar!(
            "SELECT state FROM whatsapp_app_state_versions WHERE account_id = $1 AND name = $2",
            self.account_id,
            name,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;

        sealed
            .map(|sealed| decode(&self.open(VERSIONS, name.as_bytes(), &sealed)?))
            .transpose()
    }

    async fn delete_version(&self, name: &str) -> Result<()> {
        let _order = self.writes.lock().await;
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query!(
            "DELETE FROM whatsapp_app_state_versions WHERE account_id = $1 AND name = $2",
            self.account_id,
            name,
        )
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        if name == WAPatchName::Regular.as_str() {
            clear_label_entries(&mut tx, self.account_id).await?;
        }
        tx.commit().await.map_err(db)?;

        Ok(())
    }

    async fn set_version(&self, name: &str, state: HashState) -> Result<()> {
        let sealed = self.seal(VERSIONS, name.as_bytes(), &encode(&state)?)?;
        let _order = self.writes.lock().await;
        sqlx::query!(
            "INSERT INTO whatsapp_app_state_versions (account_id, name, state) VALUES ($1, $2, $3) \
             ON CONFLICT (account_id, name) DO UPDATE SET state = EXCLUDED.state",
            self.account_id,
            name,
            sealed,
        )
        .execute(&self.pool)
        .await
        .map_err(db)?;

        Ok(())
    }

    async fn put_mutation_macs(
        &self,
        name: &str,
        version: u64,
        mutations: &[AppStateMutationMAC],
    ) -> Result<()> {
        if mutations.is_empty() {
            return Ok(());
        }
        let version = to_i64(version)?;
        let (index_macs, value_macs) = last_per_index(mutations);
        let _order = self.writes.lock().await;
        sqlx::query!(
            "INSERT INTO whatsapp_app_state_mutation_macs (account_id, name, index_mac, value_mac, version) \
             SELECT $1, $2, index_mac, value_mac, $5 FROM UNNEST($3::BYTEA[], $4::BYTEA[]) AS m (index_mac, value_mac) \
             ON CONFLICT (account_id, name, index_mac) DO UPDATE SET value_mac = EXCLUDED.value_mac, version = EXCLUDED.version",
            self.account_id,
            name,
            &index_macs,
            &value_macs,
            version,
        )
        .execute(&self.pool)
        .await
        .map_err(db)?;

        Ok(())
    }

    async fn get_mutation_mac(&self, name: &str, index_mac: &[u8]) -> Result<Option<Vec<u8>>> {
        sqlx::query_scalar!(
            "SELECT value_mac FROM whatsapp_app_state_mutation_macs \
             WHERE account_id = $1 AND name = $2 AND index_mac = $3",
            self.account_id,
            name,
            index_mac,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)
    }

    async fn get_mutation_macs(
        &self,
        name: &str,
        index_macs: &[[u8; 32]],
    ) -> Result<HashMap<[u8; 32], Vec<u8>>> {
        if index_macs.is_empty() {
            return Ok(HashMap::new());
        }
        let index_macs: Vec<Vec<u8>> = index_macs.iter().map(|mac| mac.to_vec()).collect();
        let rows = sqlx::query!(
            "SELECT index_mac, value_mac FROM whatsapp_app_state_mutation_macs \
             WHERE account_id = $1 AND name = $2 AND index_mac = ANY($3)",
            self.account_id,
            name,
            &index_macs,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;

        Ok(rows
            .into_iter()
            .filter_map(|row| Some((row.index_mac.try_into().ok()?, row.value_mac)))
            .collect())
    }

    async fn delete_mutation_macs(&self, name: &str, index_macs: &[Vec<u8>]) -> Result<()> {
        if index_macs.is_empty() {
            return Ok(());
        }
        let _order = self.writes.lock().await;
        sqlx::query!(
            "DELETE FROM whatsapp_app_state_mutation_macs WHERE account_id = $1 AND name = $2 AND index_mac = ANY($3)",
            self.account_id,
            name,
            index_macs,
        )
        .execute(&self.pool)
        .await
        .map_err(db)?;

        Ok(())
    }

    async fn commit_patch(
        &self,
        name: &str,
        state: HashState,
        removed_index_macs: &[Vec<u8>],
        added: &[AppStateMutationMAC],
    ) -> Result<()> {
        self.commit(
            name,
            state,
            MacWrite::Patch {
                removed: removed_index_macs,
                added,
            },
            None,
        )
        .await
    }

    async fn commit_patch_with_labels(
        &self,
        name: &str,
        state: HashState,
        removed_index_macs: &[Vec<u8>],
        added: &[AppStateMutationMAC],
        label_commit: Option<LabelCommit<'_>>,
    ) -> Result<()> {
        self.commit(
            name,
            state,
            MacWrite::Patch {
                removed: removed_index_macs,
                added,
            },
            label_commit,
        )
        .await
    }

    async fn commit_snapshot_with_labels(
        &self,
        name: &str,
        state: HashState,
        mutation_macs: &[AppStateMutationMAC],
        label_commit: Option<LabelCommit<'_>>,
    ) -> Result<()> {
        self.commit(name, state, MacWrite::Replace(mutation_macs), label_commit)
            .await
    }

    async fn set_version_with_labels(
        &self,
        name: &str,
        state: HashState,
        label_commit: Option<LabelCommit<'_>>,
    ) -> Result<()> {
        self.commit(name, state, MacWrite::Keep, label_commit).await
    }

    async fn read_chat_labels(&self) -> Result<ChatLabelsView> {
        let name = WAPatchName::Regular.as_str();
        let row = sqlx::query!(
            "SELECT state, label_version, label_flags FROM whatsapp_app_state_versions \
             WHERE account_id = $1 AND name = $2",
            self.account_id,
            name,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        let Some(row) = row else {
            return Ok(ChatLabelsView::uninitialized());
        };
        let hash_state = decode::<HashState>(&self.open(VERSIONS, name.as_bytes(), &row.state)?)?;
        let Some(meta) = label_meta(row.label_version, row.label_flags) else {
            return Ok(ChatLabelsView::uninitialized());
        };
        let (labels, memberships) = if meta.storage == LabelStorage::Entries {
            self.label_rows().await?
        } else {
            (Vec::new(), Vec::new())
        };
        Ok(build_chat_labels_view(
            Some(&hash_state),
            Some((meta.version, meta.complete)),
            labels,
            memberships,
        ))
    }

    async fn clear_mutation_macs(&self, name: &str) -> Result<()> {
        let _order = self.writes.lock().await;
        sqlx::query!(
            "DELETE FROM whatsapp_app_state_mutation_macs WHERE account_id = $1 AND name = $2",
            self.account_id,
            name,
        )
        .execute(&self.pool)
        .await
        .map_err(db)?;

        Ok(())
    }

    async fn get_latest_sync_key_id(&self) -> Result<Option<Vec<u8>>> {
        let _order = self.writes.lock().await;
        sqlx::query_scalar!(
            "SELECT key_id FROM whatsapp_app_state_keys WHERE account_id = $1 ORDER BY stored DESC LIMIT 1",
            self.account_id,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)
    }
}

enum MacWrite<'a> {
    Keep,
    Patch {
        removed: &'a [Vec<u8>],
        added: &'a [AppStateMutationMAC],
    },
    Replace(&'a [AppStateMutationMAC]),
}

impl PgStore {
    /// Version, mutation MACs and the `regular` label projection land in one transaction.
    /// A snapshot with no label commit invalidates that projection: `None` is not "leave it".
    async fn commit(
        &self,
        name: &str,
        state: HashState,
        macs: MacWrite<'_>,
        label_commit: Option<LabelCommit<'_>>,
    ) -> Result<()> {
        let version = to_i64(state.version)?;
        let sealed = self.seal(VERSIONS, name.as_bytes(), &encode(&state)?)?;
        let complete = state.bootstrapped && !state.mac_mismatch_fatal;
        let invalidate = label_commit.is_none()
            && matches!(macs, MacWrite::Replace(_))
            && name == WAPatchName::Regular.as_str();
        let _order = self.writes.lock().await;
        let mut tx = self.pool.begin().await.map_err(db)?;
        let storage = apply_label_commit(self, &mut tx, name, label_commit).await?;
        sqlx::query!(
            "INSERT INTO whatsapp_app_state_versions (account_id, name, state) VALUES ($1, $2, $3) \
             ON CONFLICT (account_id, name) DO UPDATE SET state = EXCLUDED.state",
            self.account_id,
            name,
            sealed,
        )
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        if let Some(storage) = storage {
            let flags = storage.flags(complete);
            sqlx::query!(
                "UPDATE whatsapp_app_state_versions SET label_version = $3, label_flags = $4 \
                 WHERE account_id = $1 AND name = $2",
                self.account_id,
                name,
                version,
                flags,
            )
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        }
        if invalidate {
            clear_label_entries(&mut tx, self.account_id).await?;
            forget_label_meta(&mut tx, self.account_id, name).await?;
        }
        match macs {
            MacWrite::Keep => {}
            MacWrite::Patch { removed, added } => {
                // Removals first, so an index the patch both removes and adds keeps the added value
                delete_mutation_macs(&mut tx, self.account_id, name, removed).await?;
                insert_mutation_macs(&mut tx, self.account_id, name, version, added).await?;
            }
            MacWrite::Replace(added) => {
                sqlx::query!(
                    "DELETE FROM whatsapp_app_state_mutation_macs WHERE account_id = $1 AND name = $2",
                    self.account_id,
                    name,
                )
                .execute(&mut *tx)
                .await
                .map_err(db)?;
                insert_mutation_macs(&mut tx, self.account_id, name, version, added).await?;
            }
        }
        tx.commit().await.map_err(db)?;

        Ok(())
    }

    async fn label_rows(&self) -> Result<(Vec<ChatLabel>, Vec<(String, String, Option<i64>)>)> {
        let rows = sqlx::query!(
            "SELECT label_id, chat_jid, sealed FROM whatsapp_chat_label_entries WHERE account_id = $1",
            self.account_id,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut labels = Vec::new();
        let mut memberships = Vec::new();
        for row in rows {
            let opened = self.open(
                LABELS,
                &label_key(&row.label_id, &row.chat_jid),
                &row.sealed,
            )?;
            if row.chat_jid.is_empty() {
                let sealed = decode::<SealedLabel>(&opened)?;
                labels.push(sealed.into_label(row.label_id));
            } else {
                let sealed = decode::<SealedMembership>(&opened)?;
                memberships.push((row.label_id, row.chat_jid, sealed.action_timestamp_ms));
            }
        }
        Ok((labels, memberships))
    }
}

fn to_i64(version: u64) -> Result<i64> {
    i64::try_from(version)
        .map_err(|_| StoreError::Validation(format!("version {version} is out of range")))
}

/// Postgres refuses an upsert that touches one row twice, so a repeated index keeps only its last
/// value, the one applying the batch in order would leave
fn last_per_index(mutations: &[AppStateMutationMAC]) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let mut seen = HashSet::new();
    mutations
        .iter()
        .rev()
        .filter(|mutation| seen.insert(mutation.index_mac.as_slice()))
        .map(|mutation| (mutation.index_mac.clone(), mutation.value_mac.clone()))
        .unzip()
}

type Tx<'a> = Transaction<'a, Postgres>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LabelStorage {
    Empty,
    Entries,
}

impl LabelStorage {
    /// Low bit: the projection is complete. Next bit: the entry rows hold it.
    fn flags(self, complete: bool) -> i32 {
        (i32::from(self == Self::Entries) << 1) | i32::from(complete)
    }
}

struct LabelMeta {
    version: u64,
    complete: bool,
    storage: LabelStorage,
}

fn label_meta(version: Option<i64>, flags: Option<i32>) -> Option<LabelMeta> {
    let flags = flags?;
    let storage = match flags {
        0 | 1 => LabelStorage::Empty,
        2 | 3 => LabelStorage::Entries,
        _ => return None,
    };
    Some(LabelMeta {
        version: u64::try_from(version?).ok()?,
        complete: (flags & 1) != 0,
        storage,
    })
}

fn fresh_genesis(prev: Option<&HashState>) -> bool {
    prev.is_none_or(|prev| prev.version == 0 && prev.hash == [0; 128])
}

fn label_key(label_id: &str, chat_jid: &str) -> Vec<u8> {
    composite(&[label_id, chat_jid])
}

#[derive(Serialize, Deserialize)]
struct SealedLabel {
    name: String,
    color: Option<i32>,
    predefined_id: Option<i32>,
    order_index: Option<i32>,
    is_active: Option<bool>,
    list_type: Option<i32>,
    is_immutable: Option<bool>,
    mute_end_time_ms: Option<i64>,
    action_timestamp_ms: Option<i64>,
}

impl SealedLabel {
    fn from_label(label: &ChatLabel) -> Self {
        Self {
            name: label.name.clone(),
            color: label.color,
            predefined_id: label.predefined_id,
            order_index: label.order_index,
            is_active: label.is_active,
            list_type: label.list_type,
            is_immutable: label.is_immutable,
            mute_end_time_ms: label.mute_end_time_ms,
            action_timestamp_ms: label.action_timestamp_ms,
        }
    }

    fn into_label(self, id: String) -> ChatLabel {
        let mut label = ChatLabel::new(id, self.name);
        label.color = self.color;
        label.predefined_id = self.predefined_id;
        label.order_index = self.order_index;
        label.is_active = self.is_active;
        label.list_type = self.list_type;
        label.is_immutable = self.is_immutable;
        label.mute_end_time_ms = self.mute_end_time_ms;
        label.action_timestamp_ms = self.action_timestamp_ms;
        label
    }
}

#[derive(Serialize, Deserialize)]
struct SealedMembership {
    action_timestamp_ms: Option<i64>,
}

/// `None` means the commit did not record a projection: either it wasn't one, or the stored
/// projection was for a different version and had to be dropped rather than patched.
async fn apply_label_commit(
    store: &PgStore,
    tx: &mut Tx<'_>,
    name: &str,
    commit: Option<LabelCommit<'_>>,
) -> Result<Option<LabelStorage>> {
    let Some(commit) = commit else {
        return Ok(None);
    };
    if name != WAPatchName::Regular.as_str() {
        return Ok(None);
    }
    let row = sqlx::query!(
        "SELECT state, label_version, label_flags FROM whatsapp_app_state_versions \
         WHERE account_id = $1 AND name = $2",
        store.account_id,
        name,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    let prev = row
        .as_ref()
        .map(|row| decode::<HashState>(&store.open(VERSIONS, name.as_bytes(), &row.state)?))
        .transpose()?;
    let meta = row
        .as_ref()
        .and_then(|row| label_meta(row.label_version, row.label_flags));
    let storage = if commit.replace || fresh_genesis(prev.as_ref()) {
        clear_label_entries(tx, store.account_id).await?;
        LabelStorage::Empty
    } else if let Some(meta) = meta
        && Some(meta.version) == prev.as_ref().map(|prev| prev.version)
    {
        meta.storage
    } else {
        clear_label_entries(tx, store.account_id).await?;
        forget_label_meta(tx, store.account_id, name).await?;
        return Ok(None);
    };
    let writes_rows = commit.ops.iter().any(|op| {
        matches!(
            op,
            LabelMutationOp::UpsertLabel(_) | LabelMutationOp::UpsertMembership(_)
        )
    });
    if storage == LabelStorage::Empty && !writes_rows {
        return Ok(Some(LabelStorage::Empty));
    }
    for op in commit.ops {
        match op {
            LabelMutationOp::UpsertLabel(label) => upsert_label(store, tx, label).await?,
            LabelMutationOp::DeleteLabel { label_id } => {
                sqlx::query!(
                    "DELETE FROM whatsapp_chat_label_entries WHERE account_id = $1 AND label_id = $2",
                    store.account_id,
                    label_id,
                )
                .execute(&mut **tx)
                .await
                .map_err(db)?;
            }
            LabelMutationOp::UpsertMembership(membership) => {
                let chat_jid = membership.chat_jid.to_string();
                let sealed = store.seal(
                    LABELS,
                    &label_key(&membership.label_id, &chat_jid),
                    &encode(&SealedMembership {
                        action_timestamp_ms: membership.action_timestamp_ms,
                    })?,
                )?;
                sqlx::query!(
                    "INSERT INTO whatsapp_chat_label_entries (account_id, label_id, chat_jid, sealed) \
                     VALUES ($1, $2, $3, $4) \
                     ON CONFLICT (account_id, label_id, chat_jid) DO UPDATE SET sealed = EXCLUDED.sealed",
                    store.account_id,
                    membership.label_id,
                    chat_jid,
                    sealed,
                )
                .execute(&mut **tx)
                .await
                .map_err(db)?;
            }
            LabelMutationOp::RemoveMembership { label_id, chat_jid } => {
                sqlx::query!(
                    "DELETE FROM whatsapp_chat_label_entries \
                     WHERE account_id = $1 AND label_id = $2 AND chat_jid = $3",
                    store.account_id,
                    label_id,
                    chat_jid.to_string(),
                )
                .execute(&mut **tx)
                .await
                .map_err(db)?;
            }
        }
    }
    Ok(Some(LabelStorage::Entries))
}

async fn upsert_label(store: &PgStore, tx: &mut Tx<'_>, label: &ChatLabel) -> Result<()> {
    let mut sealed_label = SealedLabel::from_label(label);
    if sealed_label.order_index.is_none() {
        let existing = sqlx::query_scalar!(
            "SELECT sealed FROM whatsapp_chat_label_entries \
             WHERE account_id = $1 AND label_id = $2 AND chat_jid = $3",
            store.account_id,
            label.id,
            LABEL_ROW,
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
        if let Some(existing) = existing {
            let opened = store.open(LABELS, &label_key(&label.id, LABEL_ROW), &existing)?;
            sealed_label.order_index = decode::<SealedLabel>(&opened)?.order_index;
        }
    }
    let sealed = store.seal(
        LABELS,
        &label_key(&label.id, LABEL_ROW),
        &encode(&sealed_label)?,
    )?;
    sqlx::query!(
        "INSERT INTO whatsapp_chat_label_entries (account_id, label_id, chat_jid, sealed) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (account_id, label_id, chat_jid) DO UPDATE SET sealed = EXCLUDED.sealed",
        store.account_id,
        label.id,
        LABEL_ROW,
        sealed,
    )
    .execute(&mut **tx)
    .await
    .map_err(db)?;

    Ok(())
}

async fn clear_label_entries(tx: &mut Tx<'_>, account_id: uuid::Uuid) -> Result<()> {
    sqlx::query!(
        "DELETE FROM whatsapp_chat_label_entries WHERE account_id = $1",
        account_id,
    )
    .execute(&mut **tx)
    .await
    .map_err(db)?;

    Ok(())
}

async fn forget_label_meta(tx: &mut Tx<'_>, account_id: uuid::Uuid, name: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE whatsapp_app_state_versions SET label_version = NULL, label_flags = NULL \
         WHERE account_id = $1 AND name = $2",
        account_id,
        name,
    )
    .execute(&mut **tx)
    .await
    .map_err(db)?;

    Ok(())
}

async fn delete_mutation_macs(
    tx: &mut Tx<'_>,
    account_id: uuid::Uuid,
    name: &str,
    index_macs: &[Vec<u8>],
) -> Result<()> {
    sqlx::query!(
        "DELETE FROM whatsapp_app_state_mutation_macs \
         WHERE account_id = $1 AND name = $2 AND index_mac = ANY($3)",
        account_id,
        name,
        index_macs,
    )
    .execute(&mut **tx)
    .await
    .map_err(db)?;

    Ok(())
}

async fn insert_mutation_macs(
    tx: &mut Tx<'_>,
    account_id: uuid::Uuid,
    name: &str,
    version: i64,
    mutations: &[AppStateMutationMAC],
) -> Result<()> {
    let (index_macs, value_macs) = last_per_index(mutations);
    sqlx::query!(
        "INSERT INTO whatsapp_app_state_mutation_macs (account_id, name, index_mac, value_mac, version) \
         SELECT $1, $2, index_mac, value_mac, $5 FROM UNNEST($3::BYTEA[], $4::BYTEA[]) AS m (index_mac, value_mac) \
         ON CONFLICT (account_id, name, index_mac) DO UPDATE SET value_mac = EXCLUDED.value_mac, version = EXCLUDED.version",
        account_id,
        name,
        &index_macs,
        &value_macs,
        version,
    )
    .execute(&mut **tx)
    .await
    .map_err(db)?;

    Ok(())
}
