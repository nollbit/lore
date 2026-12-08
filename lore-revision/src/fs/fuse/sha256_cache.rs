// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT
//! A count-bounded cache of the SHA-256 digests the `user.sha256` attribute answered, keyed by
//! the hash of the content address each describes, so a file asked for again reads no file
//! metadata. Eviction is the provider's shared CLOCK (`clock.rs`).

use std::sync::atomic::AtomicBool;

use dashmap::DashMap;
use lore_base::types::Hash;

use crate::fs::fuse::clock;
use crate::fs::fuse::clock::Clock;

/// Digests the cache holds at most: 64 bytes of key and digest each, a few MiB in all.
pub(crate) const SHA256_CACHE_ENTRIES: usize = 1 << 16;

struct Slot {
    digest: Hash,
    referenced: AtomicBool,
}

pub(crate) struct Sha256Cache {
    slots: DashMap<Hash, Slot>,
    clock: Clock<Hash>,
    max_entries: usize,
}

impl Sha256Cache {
    pub(crate) fn new(max_entries: usize) -> Self {
        Self {
            slots: DashMap::new(),
            clock: Clock::default(),
            max_entries,
        }
    }

    /// The digest cached for content whose address has the hash `address_hash`. A hit marks the
    /// entry referenced.
    pub(crate) fn get(&self, address_hash: &Hash) -> Option<Hash> {
        let slot = self.slots.get(address_hash)?;
        clock::mark(&slot.referenced);
        Some(slot.digest)
    }

    /// Caches `digest` for content whose address has the hash `address_hash`, then evicts until
    /// the cache holds at most its bound.
    pub(crate) fn insert(&self, address_hash: Hash, digest: Hash) {
        let slot = Slot {
            digest,
            referenced: AtomicBool::new(false),
        };
        // Each held key is on the hand once: only the insert that found none pushes it.
        if self.slots.insert(address_hash, slot).is_some() {
            return;
        }
        self.clock.push(address_hash);
        self.clock.evict(
            || self.slots.len() > self.max_entries,
            |key| clock::visit_keyed(&self.slots, key, |slot| &slot.referenced, drop),
        );
    }
}
