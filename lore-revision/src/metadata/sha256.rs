// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT
//! The SHA-256 of a file's content, recorded in the file metadata of its node.
//!
//! Recorded as two [`MetadataType::Hash`] entries: [`SHA256`], the digest, and [`SHA256_OF`], the
//! hash of the content address it was computed from. A reader trusts the digest only while
//! [`SHA256_OF`] equals the hash of the node's current content address, so a record carried onto
//! other content, as a merge copying file metadata does, is never read as describing it.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use lore_base::lore_debug;
use lore_base::lore_drain_tasks;
use lore_base::lore_limit_drain_tasks;
use lore_base::lore_spawn;
use lore_error_set::prelude::*;
use lore_storage::write_tracker::WriteTracker;
use serde::Serialize;
use tokio::task::JoinSet;
use zerocopy::IntoBytes;

use super::Metadata;
use super::MetadataType;
use super::SHA256;
use super::SHA256_OF;
use super::set::SetError;
use super::set::load_staged;
use super::set::set_node_entries;
use super::set::store_staged;
use crate::event;
use crate::immutable;
use crate::lore::Hash;
use crate::lore::execution_context;
use crate::node;
use crate::node::Node;
use crate::node::NodeExtFlags;
use crate::node::NodeFileMetadata;
use crate::node::NodeFileMetadataBlock;
use crate::node::NodeID;
use crate::node::ROOT_NODE;
use crate::node::SiblingCycleGuard;
use crate::repository::RepositoryContext;
use crate::repository::RepositoryWriteToken;
use crate::state::State;

/// Most files [`backfill`] hashes at once.
const BACKFILL_TASKS: usize = 64;

/// Data for the event reporting what a backfill of SHA-256 records found.
#[repr(C)]
#[derive(
    Clone, Debug, PartialEq, Serialize, bitcode::Encode, bitcode::Decode, lore_macro::WireSchema,
)]
#[serde(rename_all = "camelCase")]
pub struct LoreMetadataSha256EventData {
    /// Files whose SHA-256 was recorded, or in a dry run would be.
    pub recorded: u64,
    /// Files whose file metadata already records the SHA-256 of their content.
    pub present: u64,
    /// Files left without a record: those changed locally, which a commit records, and those
    /// without stored content, which an empty file is not. Links count here too, and are not
    /// entered.
    pub skipped: u64,
}

/// The SHA-256 `metadata` records for content whose address has the hash `address_hash`, and
/// `None` where it records none, or one computed from other content.
pub fn recorded_for(metadata: &Metadata, address_hash: Hash) -> Option<Hash> {
    let of = metadata.find_typed(SHA256_OF).ok().flatten()?;
    let digest = metadata.find_typed(SHA256).ok().flatten()?;
    if of.1 != MetadataType::Hash || digest.1 != MetadataType::Hash {
        return None;
    }
    let of = Metadata::to_hash(of.0).ok()?;
    (of == address_hash)
        .then(|| Metadata::to_hash(digest.0).ok())
        .flatten()
}

/// Records `digest` as the SHA-256 of the content whose address has the hash `address_hash`, in
/// the file metadata of node `node` of `state`, keeping its other entries. The metadata blob is
/// written through `tracker` where one is given.
pub(crate) async fn record(
    repository: &Arc<RepositoryContext>,
    state: &State,
    node: NodeID,
    address_hash: Hash,
    digest: Hash,
    tracker: Option<Arc<WriteTracker>>,
) -> Result<(), SetError> {
    set_node_entries(
        repository,
        state,
        node,
        &[
            (SHA256.as_bytes(), digest.as_bytes(), MetadataType::Hash),
            (
                SHA256_OF.as_bytes(),
                address_hash.as_bytes(),
                MetadataType::Hash,
            ),
        ],
        tracker,
    )
    .await
    .map(drop)
}

/// [`record`] for a commit, which records nothing and answers `false` where the metadata blob the
/// node holds is not found, locally or on a remote in reach. The record the blob holds is then for
/// other content, which readers do not trust, and a backfill records the new one.
pub(crate) async fn record_committed(
    repository: &Arc<RepositoryContext>,
    state: &State,
    node: NodeID,
    address_hash: Hash,
    digest: Hash,
    tracker: Option<Arc<WriteTracker>>,
) -> Result<bool, SetError> {
    match record(repository, state, node, address_hash, digest, tracker).await {
        Ok(()) => Ok(true),
        Err(err) if err.is_address_not_found() || err.is_payload_not_found() => {
            lore_debug!(
                "Not recording the SHA-256 of node {node}, its metadata is unreadable: {err}"
            );
            Ok(false)
        }
        Err(err) => Err(err),
    }
}

/// The SHA-256 the file metadata of node `node` of `state` records for content whose address has
/// the hash `address_hash`, as [`recorded_for`] reads it.
async fn recorded_on_node(
    repository: &Arc<RepositoryContext>,
    state: &State,
    node: NodeID,
    address_hash: Hash,
) -> Result<Option<Hash>, SetError> {
    let metadata_node = node::node_to_file_metadata(node);
    let metadata_hash = state
        .block_file_metadata(
            repository.clone(),
            NodeFileMetadataBlock::index(metadata_node),
        )
        .await
        .forward_any::<SetError>("Failed to deserialize metadata block")?
        .read()
        .node(NodeFileMetadata::index(metadata_node))
        .metadata;
    if metadata_hash.is_zero() {
        return Ok(None);
    }
    let metadata = Metadata::deserialize(repository.clone(), metadata_hash)
        .await
        .forward::<SetError>("Failed to deserialize metadata")?;
    Ok(recorded_for(&metadata, address_hash))
}

/// The metadata blob `copied`, copied onto a node from another node, with the SHA-256 record that
/// `previous`, the node's own metadata blob before the copy, holds for the node's content address,
/// whose hash is `address_hash`, set on it where `copied` holds none for that address. `copied`
/// itself where it holds one already, or `previous` holds none.
pub(crate) async fn carried(
    repository: &Arc<RepositoryContext>,
    copied: Hash,
    previous: Hash,
    address_hash: Hash,
) -> Result<Hash, SetError> {
    if previous.is_zero() || address_hash.is_zero() || copied == previous {
        return Ok(copied);
    }
    let mut metadata = if copied.is_zero() {
        Metadata::new()
    } else {
        Metadata::deserialize(repository.clone(), copied)
            .await
            .forward::<SetError>("Failed to deserialize metadata")?
    };
    if recorded_for(&metadata, address_hash).is_some() {
        return Ok(copied);
    }
    let previous = Metadata::deserialize(repository.clone(), previous)
        .await
        .forward::<SetError>("Failed to deserialize metadata")?;
    let Some(digest) = recorded_for(&previous, address_hash) else {
        return Ok(copied);
    };
    metadata
        .set_hash(SHA256, digest)
        .forward::<SetError>("Failed to set metadata")?;
    metadata
        .set_hash(SHA256_OF, address_hash)
        .forward::<SetError>("Failed to set metadata")?;
    metadata
        .serialize(repository.clone())
        .await
        .forward::<SetError>("Failed to write metadata")
}

/// Records, in the staged file metadata of every file under `paths`, the SHA-256 of its content
/// where none is recorded for its content address, as a commit records it for content it writes.
/// Every file of the tree where `paths` is empty.
///
/// The digest is computed from the content the store holds under the file's address, fetched from
/// the remote where the local store lacks it; an empty file's is not read. Files changed locally,
/// files without stored content and links are left as they are. The change is staged for the next
/// commit; in a dry run nothing is read or written. A failure walking the tree stops the walk,
/// and the files already dispatched finish before it is returned. Sends
/// [`event::LoreEvent::MetadataSha256`] with the counts it returns.
pub async fn backfill(
    repository: Arc<RepositoryContext>,
    token: &RepositoryWriteToken,
    paths: &[&str],
) -> Result<LoreMetadataSha256EventData, SetError> {
    let dry_run = execution_context().globals().dry_run();
    let (state, current_revision) = load_staged(&repository).await?;

    let mut pending = Vec::with_capacity(paths.len().max(1));
    if paths.is_empty() {
        pending.push(ROOT_NODE);
    }
    for path in paths {
        pending.push(
            super::file_node_outside_links(&state, &repository, path)
                .await
                .forward_any::<SetError>("finding the path's node")?,
        );
    }

    let counts = Arc::new(BackfillCounts::default());
    let mut tasks = JoinSet::new();
    let mut walked = Ok(());
    let mut dispatched = Ok(());
    while let Some(node_id) = pending.pop() {
        let node = match state
            .node(repository.clone(), node_id)
            .await
            .forward_any::<SetError>("reading a node")
        {
            Ok(node) => node,
            Err(err) => {
                walked = Err(err);
                break;
            }
        };
        if node.is_discarded() {
            continue;
        }
        if node.is_link() {
            counts.skipped.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if node.is_directory() {
            walked = push_children(&repository, &state, node_id, &node, &mut pending).await;
            if walked.is_err() {
                break;
            }
            continue;
        }
        if node.has_any_change_flags()
            || node.ext_flags().contains(NodeExtFlags::LocalContent)
            || (node.address.is_zero() && node.size != 0)
        {
            counts.skipped.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        let repository = repository.clone();
        let state = state.clone();
        let counts = counts.clone();
        lore_spawn!(tasks, {
            async move { backfill_file(&repository, &state, node_id, &node, dry_run, &counts).await }
        });
        dispatched =
            lore_limit_drain_tasks!(tasks, BACKFILL_TASKS, SetError::internal("task failed"));
        if dispatched.is_err() {
            break;
        }
    }
    let drained = lore_drain_tasks!(tasks, SetError::internal("task failed"));
    walked.and(dispatched).and(drained)?;

    if !dry_run {
        store_staged(&repository, token, &state, current_revision).await?;
    }

    let counts = LoreMetadataSha256EventData {
        recorded: counts.recorded.load(Ordering::Relaxed),
        present: counts.present.load(Ordering::Relaxed),
        skipped: counts.skipped.load(Ordering::Relaxed),
    };
    event::LoreEvent::MetadataSha256(counts.clone()).send();
    Ok(counts)
}

#[derive(Default)]
struct BackfillCounts {
    recorded: AtomicU64,
    present: AtomicU64,
    skipped: AtomicU64,
}

/// Pushes each child of directory `node`, node `node_id` of `state`, onto `pending`.
async fn push_children(
    repository: &Arc<RepositoryContext>,
    state: &State,
    node_id: NodeID,
    node: &Node,
    pending: &mut Vec<NodeID>,
) -> Result<(), SetError> {
    let mut cycle = SiblingCycleGuard::new(node_id);
    let mut child = node.child();
    while let Some(child_id) = child {
        let child_node = state
            .node(repository.clone(), child_id)
            .await
            .forward_any::<SetError>("reading a node")?;
        child_node
            .walk_step(child_id, node_id, &mut cycle)
            .forward_any::<SetError>("walking the tree")?;
        pending.push(child_id);
        child = child_node.sibling();
    }
    Ok(())
}

/// Records the SHA-256 of the stored content of file `node`, node `node_id` of `state`, where its
/// file metadata records none for its address, and counts which it was.
async fn backfill_file(
    repository: &Arc<RepositoryContext>,
    state: &State,
    node_id: NodeID,
    node: &Node,
    dry_run: bool,
    counts: &BackfillCounts,
) -> Result<(), SetError> {
    let address = node.address;
    if recorded_on_node(repository, state, node_id, address.hash)
        .await?
        .is_some()
    {
        counts.present.fetch_add(1, Ordering::Relaxed);
        return Ok(());
    }
    if !dry_run {
        let digest = immutable::sha256_of_stored(repository, address, node.size)
            .await
            .forward::<SetError>("hashing stored content")?;
        record(repository, state, node_id, address.hash, digest, None).await?;
    }
    counts.recorded.fetch_add(1, Ordering::Relaxed);
    Ok(())
}
