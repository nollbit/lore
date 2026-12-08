// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT
//! The SHA-256 of a file's content, recorded in the file metadata of its node.
//!
//! Recorded as two [`MetadataType::Hash`] entries: [`SHA256`], the digest, and [`SHA256_OF`], the
//! hash of the content address it was computed from. A reader trusts the digest only while
//! [`SHA256_OF`] equals the hash of the node's current content address, so a record carried onto
//! other content, as a merge copying file metadata does, is never read as describing it.

use std::sync::Arc;

use lore_error_set::prelude::*;
use lore_storage::write_tracker::WriteTracker;
use zerocopy::IntoBytes;

use super::Metadata;
use super::MetadataType;
use super::SHA256;
use super::SHA256_OF;
use super::set::SetError;
use super::set::set_node_entries;
use crate::immutable;
use crate::lore::Address;
use crate::lore::Hash;
use crate::node;
use crate::node::NodeFileMetadata;
use crate::node::NodeFileMetadataBlock;
use crate::node::NodeID;
use crate::repository::RepositoryContext;
use crate::state::State;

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

/// Records the SHA-256 of the `size` bytes `repository`'s store holds under `address` in the file
/// metadata of node `node` of `state`, as [`record`] does. The content is read back from the store,
/// so the digest describes exactly what `address` names; nothing is read where the node records
/// the digest for `address` already.
pub(crate) async fn record_stored(
    repository: &Arc<RepositoryContext>,
    state: &State,
    node: NodeID,
    address: Address,
    size: u64,
    tracker: Option<Arc<WriteTracker>>,
) -> Result<(), SetError> {
    if recorded_on_node(repository, state, node, address.hash)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let digest = immutable::sha256_of_stored(repository, address, size)
        .await
        .forward::<SetError>("hashing stored content")?;
    record(repository, state, node, address.hash, digest, tracker).await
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
