//! Notices that a chat kept a new message, and how many waits may listen at once.
//!
//! A waiter subscribes before it reads, so a message saved in between is still in the database
//! when it looks. If the notice is missed or the channel overflows, that read is the fallback.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

use tokio::sync::broadcast;
use uuid::Uuid;

/// Waits one connection may hold at once
pub const WAITS_PER_CONNECTION: u32 = 4;
/// Waits one WhatsApp account may hold at once, across its connections
pub const WAITS_PER_ACCOUNT: u32 = 8;
/// Notices kept per chat. A waiter that falls behind reads the database instead.
const CAPACITY: usize = 64;

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ChatKey {
    pub account_id: Uuid,
    pub chat_type: String,
    pub chat_id: String,
}

#[derive(Clone, Default)]
pub struct Arrivals {
    inner: Arc<Mutex<HashMap<ChatKey, broadcast::Sender<()>>>>,
}

impl Arrivals {
    pub fn subscribe(&self, key: ChatKey) -> broadcast::Receiver<()> {
        let mut chats = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        chats.retain(|_, sender| sender.receiver_count() > 0);
        let sender = chats
            .entry(key)
            .or_insert_with(|| broadcast::channel(CAPACITY).0);
        let receiver = sender.subscribe();
        drop(chats);
        receiver
    }

    pub fn notify(&self, key: &ChatKey) {
        let mut chats = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(sender) = chats.get(key) else {
            return;
        };
        let _ = sender.send(());
        if sender.receiver_count() == 0 {
            chats.remove(key);
        }
    }

    /// One notice per chat in a batch that was just kept
    pub fn notify_saved(&self, account_id: Uuid, chat_types: &[String], chat_ids: &[String]) {
        let mut chats = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut seen = HashSet::new();
        for (chat_type, chat_id) in chat_types.iter().zip(chat_ids) {
            if !seen.insert((chat_type.as_str(), chat_id.as_str())) {
                continue;
            }
            let key = ChatKey {
                account_id,
                chat_type: chat_type.clone(),
                chat_id: chat_id.clone(),
            };
            let Some(sender) = chats.get(&key) else {
                continue;
            };
            let _ = sender.send(());
            if sender.receiver_count() == 0 {
                chats.remove(&key);
            }
        }
    }
}

/// Why another wait can't start
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitCap {
    Connection,
    Account,
}

#[derive(Clone, Default)]
pub struct WaitSlots {
    inner: Arc<Mutex<Counts>>,
}

#[derive(Default)]
struct Counts {
    connections: HashMap<Uuid, u32>,
    accounts: HashMap<Uuid, u32>,
}

/// Held until the wait ends, including when the request is cancelled
#[must_use = "dropping the permit frees the wait"]
pub struct WaitPermit {
    slots: Arc<Mutex<Counts>>,
    connection_id: Uuid,
    account_id: Option<Uuid>,
}

impl WaitSlots {
    /// `account_id` is empty when the owner has no WhatsApp account yet, so only the connection
    /// cap applies
    ///
    /// # Errors
    /// [`WaitCap::Connection`] or [`WaitCap::Account`] when that many waits are already open.
    pub fn try_acquire(
        &self,
        connection_id: Uuid,
        account_id: Option<Uuid>,
    ) -> Result<WaitPermit, WaitCap> {
        let mut counts = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let connection = counts.connections.get(&connection_id).copied().unwrap_or(0);
        if connection >= WAITS_PER_CONNECTION {
            return Err(WaitCap::Connection);
        }
        if let Some(account_id) = account_id {
            let account = counts.accounts.get(&account_id).copied().unwrap_or(0);
            if account >= WAITS_PER_ACCOUNT {
                return Err(WaitCap::Account);
            }
            counts.accounts.insert(account_id, account + 1);
        }
        counts.connections.insert(connection_id, connection + 1);
        drop(counts);
        Ok(WaitPermit {
            slots: Arc::clone(&self.inner),
            connection_id,
            account_id,
        })
    }
}

impl Drop for WaitPermit {
    fn drop(&mut self) {
        let mut counts = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        release(&mut counts.connections, self.connection_id);
        if let Some(account_id) = self.account_id {
            release(&mut counts.accounts, account_id);
        }
    }
}

fn release(map: &mut HashMap<Uuid, u32>, id: Uuid) {
    match map.get(&id).copied() {
        Some(0 | 1) => {
            map.remove(&id);
        }
        Some(count) => {
            map.insert(id, count - 1);
        }
        None => {}
    }
}
