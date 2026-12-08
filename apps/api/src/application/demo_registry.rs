//! Volatile RAM-only registry for active `is_demo = true` landing-page demo drops (`AD-4`, `AD-9`, `NFR-4`).

use std::collections::VecDeque;
use std::fmt;

use serde::Serialize;
use tokio::sync::RwLock;
use zeroize::Zeroizing;

use crate::domain::models::{DropId, DropStatus, FileType};

/// Fixed pre-seeded landing-page demo drop slots ordered deterministically (`HdImage` then `ZipArchive`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DemoSlot {
    HdImage = 0,
    ZipArchive = 1,
}

impl DemoSlot {
    pub const ALL: [Self; 2] = [Self::HdImage, Self::ZipArchive];

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Active demo slot record held strictly in volatile RAM (`#s` inside `Zeroizing<String>`).
#[derive(Clone)]
pub struct DemoDropEntry {
    pub slot: DemoSlot,
    pub drop_id: DropId,
    pub filename: String,
    pub file_type: FileType,
    pub plaintext_size_bytes: u64,
    pub net_udt_base: String,
    pub fee_base: String,
    pub buyer_total_base: String,
    pub salt_b64url: Zeroizing<String>,
    pub expires_at: i64,
    pub created_at: i64,
}

impl fmt::Debug for DemoDropEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DemoDropEntry")
            .field("slot", &self.slot)
            .field("drop_id", &self.drop_id)
            .field("filename", &self.filename)
            .field("file_type", &self.file_type)
            .field("plaintext_size_bytes", &self.plaintext_size_bytes)
            .field("net_udt_base", &self.net_udt_base)
            .field("fee_base", &self.fee_base)
            .field("buyer_total_base", &self.buyer_total_base)
            .field("salt_b64url", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .field("created_at", &self.created_at)
            .finish()
    }
}

fn serialize_zeroizing_string<S>(
    value: &Zeroizing<String>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(value.as_str())
}

/// JSON DTO returned inside `GET /api/demo-drops` (`{ "drops": [...] }`).
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct DemoDropDto {
    pub drop_id: DropId,
    pub filename: String,
    pub file_type: FileType,
    pub plaintext_size_bytes: u64,
    pub net_udt_base: String,
    pub fee_base: String,
    pub buyer_total_base: String,
    #[serde(serialize_with = "serialize_zeroizing_string")]
    pub salt_b64url: Zeroizing<String>,
    pub status: DropStatus,
}

impl fmt::Debug for DemoDropDto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DemoDropDto")
            .field("drop_id", &self.drop_id)
            .field("filename", &self.filename)
            .field("file_type", &self.file_type)
            .field("plaintext_size_bytes", &self.plaintext_size_bytes)
            .field("net_udt_base", &self.net_udt_base)
            .field("fee_base", &self.fee_base)
            .field("buyer_total_base", &self.buyer_total_base)
            .field("salt_b64url", &"[REDACTED]")
            .field("status", &self.status)
            .finish()
    }
}

const MAX_TRACKED_PRUNED_IDS: usize = 64;

#[derive(Default)]
struct DemoRegistryState {
    slots: [Option<DemoDropEntry>; 2],
    pruned_ids: VecDeque<DropId>,
}

/// Volatile RAM registry holding the active `HdImage` and `ZipArchive` demo drop slots.
///
/// `#s` (`salt_b64url`) is stored strictly inside `Zeroizing<String>` and immediately dropped/wiped
/// when a slot transitions out of `Pending`, expires, or is purged by `TtlSweeper`.
#[derive(Default)]
pub struct DemoDropRegistry {
    state: RwLock<DemoRegistryState>,
}

impl DemoDropRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: RwLock::new(DemoRegistryState::default()),
        }
    }

    /// Inserts or replaces `entry` in its deterministic [`DemoSlot`].
    pub async fn upsert_slot(&self, entry: DemoDropEntry) {
        let mut guard = self.state.write().await;
        guard.pruned_ids.retain(|id| id != &entry.drop_id);
        for slot_entry in &mut guard.slots {
            if slot_entry
                .as_ref()
                .is_some_and(|existing| existing.drop_id == entry.drop_id)
            {
                *slot_entry = None;
            }
        }
        let idx = entry.slot.index();
        guard.slots[idx] = Some(entry);
    }

    /// Removes any active or previously pruned pre-seeded demo ID matching `drop_id`
    /// (immediately zeroizing `#s`), returning `true` if recognized as a seeded demo drop.
    pub async fn remove_by_drop_id(&self, drop_id: &DropId) -> bool {
        let mut guard = self.state.write().await;
        let mut removed = false;
        for slot_entry in &mut guard.slots {
            if slot_entry
                .as_ref()
                .is_some_and(|existing| &existing.drop_id == drop_id)
            {
                *slot_entry = None;
                removed = true;
            }
        }
        let prev_len = guard.pruned_ids.len();
        guard.pruned_ids.retain(|id| id != drop_id);
        if guard.pruned_ids.len() < prev_len {
            removed = true;
        }
        removed
    }

    /// Returns active demo entries in deterministic slot order (`HdImage` then `ZipArchive`).
    pub async fn snapshot_entries(&self) -> Vec<DemoDropEntry> {
        let guard = self.state.read().await;
        let mut out = Vec::with_capacity(2);
        for slot in DemoSlot::ALL {
            if let Some(entry) = &guard.slots[slot.index()] {
                out.push(entry.clone());
            }
        }
        out
    }

    /// Returns currently occupied [`DemoSlot`] variants in deterministic order.
    pub async fn occupied_slots(&self) -> Vec<DemoSlot> {
        let guard = self.state.read().await;
        let mut out = Vec::with_capacity(2);
        for slot in DemoSlot::ALL {
            if guard.slots[slot.index()].is_some() {
                out.push(slot);
            }
        }
        out
    }

    /// Prunes every entry for which `is_stale(entry)` returns `true`, zeroizing removed `#s`
    /// while retaining the evicted `drop_id` so subsequent `Expired` commits still purge `K`.
    pub async fn prune_stale_entries<F>(&self, mut is_stale: F) -> usize
    where
        F: FnMut(&DemoDropEntry) -> bool,
    {
        let mut guard = self.state.write().await;
        let mut pruned = 0usize;
        let mut evicted_ids = Vec::new();
        for slot_entry in &mut guard.slots {
            if slot_entry.as_ref().is_some_and(&mut is_stale)
                && let Some(entry) = slot_entry.take()
            {
                evicted_ids.push(entry.drop_id);
                pruned += 1;
            }
        }
        for drop_id in evicted_ids {
            if !guard.pruned_ids.contains(&drop_id) {
                if guard.pruned_ids.len() >= MAX_TRACKED_PRUNED_IDS {
                    guard.pruned_ids.pop_front();
                }
                guard.pruned_ids.push_back(drop_id);
            }
        }
        pruned
    }
}

#[cfg(test)]
mod tests {
    use zeroize::Zeroizing;

    use crate::domain::models::{DropId, FileType};

    use super::{DemoDropEntry, DemoDropRegistry, DemoSlot};

    #[tokio::test]
    async fn pruned_seeded_drop_ids_stay_recognized_by_remove_by_drop_id() {
        let registry = DemoDropRegistry::new();
        let drop_id = DropId::new();
        registry
            .upsert_slot(DemoDropEntry {
                slot: DemoSlot::HdImage,
                drop_id: drop_id.clone(),
                filename: "demo.png".to_string(),
                file_type: FileType::Png,
                plaintext_size_bytes: 128,
                net_udt_base: "1000".to_string(),
                fee_base: "15".to_string(),
                buyer_total_base: "1015".to_string(),
                salt_b64url: Zeroizing::new("abcdefghijklmnop".to_string()),
                expires_at: 100,
                created_at: 10,
            })
            .await;

        assert_eq!(registry.prune_stale_entries(|_| true).await, 1);
        assert!(registry.snapshot_entries().await.is_empty());
        assert!(registry.remove_by_drop_id(&drop_id).await);
        assert!(!registry.remove_by_drop_id(&drop_id).await);
    }
}
