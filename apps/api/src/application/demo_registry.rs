//! Volatile RAM-only registry for active `is_demo = true` landing-page demo drops (`AD-4`, `AD-9`, `NFR-4`).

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

/// Volatile RAM registry holding the active `HdImage` and `ZipArchive` demo drop slots.
///
/// `#s` (`salt_b64url`) is stored strictly inside `Zeroizing<String>` and immediately dropped/wiped
/// when a slot transitions out of `Pending`, expires, or is purged by `TtlSweeper`.
#[derive(Default)]
pub struct DemoDropRegistry {
    slots: RwLock<[Option<DemoDropEntry>; 2]>,
}

impl DemoDropRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            slots: RwLock::new([None, None]),
        }
    }

    /// Inserts or replaces `entry` in its deterministic [`DemoSlot`].
    pub async fn upsert_slot(&self, entry: DemoDropEntry) {
        let mut guard = self.slots.write().await;
        for slot_entry in guard.iter_mut() {
            if slot_entry
                .as_ref()
                .is_some_and(|existing| existing.drop_id == entry.drop_id)
            {
                *slot_entry = None;
            }
        }
        let idx = entry.slot.index();
        guard[idx] = Some(entry);
    }

    /// Removes any active demo entry matching `drop_id` (immediately zeroizing `#s`), returning
    /// `true` if an entry was removed.
    pub async fn remove_by_drop_id(&self, drop_id: &DropId) -> bool {
        let mut guard = self.slots.write().await;
        let mut removed = false;
        for slot_entry in guard.iter_mut() {
            if slot_entry
                .as_ref()
                .is_some_and(|existing| &existing.drop_id == drop_id)
            {
                *slot_entry = None;
                removed = true;
            }
        }
        removed
    }

    /// Returns active demo entries in deterministic slot order (`HdImage` then `ZipArchive`).
    pub async fn snapshot_entries(&self) -> Vec<DemoDropEntry> {
        let guard = self.slots.read().await;
        let mut out = Vec::with_capacity(2);
        for slot in DemoSlot::ALL {
            if let Some(entry) = &guard[slot.index()] {
                out.push(entry.clone());
            }
        }
        out
    }

    /// Returns currently occupied [`DemoSlot`] variants in deterministic order.
    pub async fn occupied_slots(&self) -> Vec<DemoSlot> {
        let guard = self.slots.read().await;
        let mut out = Vec::with_capacity(2);
        for slot in DemoSlot::ALL {
            if guard[slot.index()].is_some() {
                out.push(slot);
            }
        }
        out
    }

    /// Prunes every entry for which `is_stale(entry)` returns `true`, zeroizing removed `#s`.
    pub async fn prune_stale_entries<F>(&self, mut is_stale: F) -> usize
    where
        F: FnMut(&DemoDropEntry) -> bool,
    {
        let mut guard = self.slots.write().await;
        let mut pruned = 0usize;
        for slot_entry in guard.iter_mut() {
            if slot_entry.as_ref().is_some_and(&mut is_stale) {
                *slot_entry = None;
                pruned += 1;
            }
        }
        pruned
    }
}
