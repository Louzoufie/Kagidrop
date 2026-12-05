//! Volatile RAM `PreimageVault` adapter (`AD-6`, `FR-3`, `NFR-4`).
//!
//! Stores unrevealed preimages `K` and `withhold_settle` flags strictly in process memory,
//! never persisting `#s` or unrevealed `K` to disk, SQLite, or logs.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::RwLock;
use zeroize::Zeroizing;

use crate::domain::models::DropId;
use crate::domain::ports::PreimageVault;

#[derive(Default)]
struct VaultState {
    // Store Arc<Zeroizing<[u8; 32]>> so HashMap bucket resizing only moves pointers,
    // never bitwise-copying raw secret bytes into freed hash table slabs.
    preimages: HashMap<DropId, Arc<Zeroizing<[u8; 32]>>>,
    withhold_settle: HashSet<DropId>,
}

/// Thread-safe volatile RAM vault holding unrevealed preimages `K` and `withhold_settle` flags.
pub struct RamPreimageVault {
    state: RwLock<VaultState>,
}

impl fmt::Debug for RamPreimageVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (preimage_count, withhold_count) = match self.state.try_read() {
            Ok(guard) => (Some(guard.preimages.len()), Some(guard.withhold_settle.len())),
            Err(_) => (None, None),
        };
        f.debug_struct("RamPreimageVault")
            .field("preimage_entries", &preimage_count)
            .field("withhold_entries", &withhold_count)
            .field("secrets", &"[REDACTED]")
            .finish()
    }
}

impl Default for RamPreimageVault {
    fn default() -> Self {
        Self::new()
    }
}

impl RamPreimageVault {
    /// Creates an empty volatile `RamPreimageVault`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: RwLock::new(VaultState::default()),
        }
    }

    /// Returns the number of unrevealed preimages currently held in volatile RAM.
    pub async fn len(&self) -> usize {
        self.state.read().await.preimages.len()
    }

    /// Returns `true` when no unrevealed preimages are held in volatile RAM.
    pub async fn is_empty(&self) -> bool {
        self.state.read().await.preimages.is_empty()
    }

    /// Returns `true` if a volatile preimage `K` is currently present for `drop_id`.
    pub async fn contains(&self, drop_id: &DropId) -> bool {
        self.state.read().await.preimages.contains_key(drop_id)
    }
}

#[async_trait]
impl PreimageVault for RamPreimageVault {
    async fn insert(&self, drop_id: &DropId, preimage: Zeroizing<[u8; 32]>) {
        self.state
            .write()
            .await
            .preimages
            .insert(drop_id.clone(), Arc::new(preimage));
    }

    async fn get(&self, drop_id: &DropId) -> Option<Zeroizing<[u8; 32]>> {
        self.state
            .read()
            .await
            .preimages
            .get(drop_id)
            .map(|arc| Zeroizing::new(***arc))
    }

    async fn remove(&self, drop_id: &DropId) {
        let mut guard = self.state.write().await;
        guard.preimages.remove(drop_id);
        guard.withhold_settle.remove(drop_id);
    }

    async fn set_withhold_settle(&self, drop_id: &DropId, withhold: bool) {
        let mut guard = self.state.write().await;
        if withhold {
            guard.withhold_settle.insert(drop_id.clone());
        } else {
            guard.withhold_settle.remove(drop_id);
        }
    }

    async fn is_withhold_settle(&self, drop_id: &DropId) -> bool {
        self.state.read().await.withhold_settle.contains(drop_id)
    }
}
