// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT
use std::sync::Arc;

use lore_base::lore_drain_tasks;
use lore_base::lore_limit_drain_tasks;
use lore_base::lore_spawn;
use lore_error_set::prelude::*;
use lore_storage::write_tracker::WriteTracker;
use tokio::task::JoinSet;
use zerocopy::IntoBytes;

use crate::errors::AddressNotFound;
use crate::errors::Disconnected;
use crate::errors::FileNotFound;
use crate::errors::InvalidArguments;
use crate::errors::InvalidPath;
use crate::errors::LinkNotFound;
use crate::errors::Maintenance;
use crate::errors::NoRemote;
use crate::errors::NodeNotFound;
use crate::errors::NotAuthenticated;
use crate::errors::NotAuthorized;
use crate::errors::NotConnected;
use crate::errors::NotFound;
use crate::errors::NotSupported;
use crate::errors::Oversized;
use crate::errors::PayloadNotFound;
use crate::errors::SlowDown;
use crate::errors::WriteRequired;
use crate::event;
use crate::lore::Address;
use crate::lore::Hash;
use crate::metadata::Metadata;
use crate::metadata::MetadataType;
use crate::metadata::store_binary_payload;
use crate::node;
use crate::node::NodeFileMetadata;
use crate::node::NodeFileMetadataBlock;
use crate::node::NodeID;
use crate::repository::RepositoryContext;
use crate::repository::RepositoryWriteToken;
use crate::state;
use crate::state::State;

#[error_set]
pub enum SetError {
    InvalidArguments,
    NodeNotFound,
    LinkNotFound,
    NotFound,
    WriteRequired,
    Oversized,
    InvalidPath,
    AddressNotFound,
    PayloadNotFound,
    Disconnected,
    SlowDown,
    Maintenance,
    NotConnected,
    NoRemote,
    NotAuthenticated,
    NotAuthorized,
    NotSupported,
    FileNotFound,
}

pub(crate) async fn set_revision(
    repository: Arc<RepositoryContext>,
    token: &RepositoryWriteToken,
    keys: &[&[u8]],
    values: &[&[u8]],
    formats: &[MetadataType],
) -> Result<(), SetError> {
    if keys.len() != values.len() || keys.len() != formats.len() {
        return Err(InvalidArguments {
            reason: format!(
                "metadata requires matching keys, values, and formats (got {} keys, {} values, {} formats)",
                keys.len(),
                values.len(),
                formats.len()
            ),
        }
        .into());
    }

    let (current_revision, _current_branch) = crate::instance::load_current_anchor(&repository)
        .await
        .forward::<SetError>("Failed to deserialize current revision anchor")?;
    let staged_revision = crate::instance::load_staged_revision(&repository)
        .await
        .ok()
        .flatten()
        .unwrap_or(current_revision);

    let state =
        state::State::deserialize_staged(repository.clone(), staged_revision, current_revision)
            .await
            .forward_any::<SetError>("Failed to deserialize state")?;

    let metadata_hash = if current_revision == staged_revision {
        Hash::default()
    } else {
        state.metadata_hash()
    };
    let mut metadata = if metadata_hash.is_zero() {
        Metadata::new()
    } else {
        Metadata::deserialize(repository.clone(), metadata_hash)
            .await
            .forward::<SetError>("Failed to deserialize metadata")?
    };

    for i in 0..keys.len() {
        let key = keys[i];
        let value = values[i];
        let format = formats[i];

        if format == MetadataType::Binary {
            let address = store_binary_payload::<SetError>(&repository, value).await?;
            metadata
                .set(key, address.as_bytes(), MetadataType::Address)
                .forward::<SetError>("Failed to set metadata")?;
        } else {
            metadata
                .set(key, value, format)
                .forward::<SetError>("Failed to set metadata")?;
        }
    }

    let metadata_hash = metadata
        .serialize(repository.clone())
        .await
        .forward::<SetError>("Failed to write metadata")?;

    // Re-parenting a state of the current revision drops that revision's metadata, so the
    // metadata built above is set after it.
    state.reparent_onto(current_revision);
    state.set_metadata_hash(metadata_hash);

    // Serialize the new current state
    let signature = state
        .serialize(repository.clone(), token)
        .await
        .forward_any::<SetError>("Failed to serialize revision state")?;

    crate::instance::store_staged_anchor(&repository, signature)
        .await
        .forward::<SetError>("Failed to serialize staged revision anchor")?;

    event::metadata::send(&metadata);

    Ok(())
}

/// Boxed version of [`set_revision`] for cross-crate use.
pub fn set_revision_boxed<'a>(
    repository: Arc<RepositoryContext>,
    token: &'a RepositoryWriteToken,
    keys: &'a [&'a [u8]],
    values: &'a [&'a [u8]],
    formats: &'a [MetadataType],
) -> crate::BoxFuture<'a, Result<(), SetError>> {
    Box::pin(set_revision(repository, token, keys, values, formats))
}

#[allow(clippy::too_many_arguments)]
async fn set_file_task(
    repository: Arc<RepositoryContext>,
    state: Arc<State>,
    path: &str,
    keys: &[Vec<u8>],
    values: &[Vec<u8>],
    formats: &[MetadataType],
    events: bool,
) -> Result<(), SetError> {
    let node = super::file_node_outside_links(&state, &repository, path)
        .await
        .forward_any::<SetError>("finding the path's node")?;

    let entries: Vec<_> = (0..keys.len())
        .map(|index| {
            (
                keys[index].as_slice(),
                values[index].as_slice(),
                formats[index],
            )
        })
        .collect();
    let metadata = set_node_entries(&repository, &state, node, &entries, None).await?;

    if events {
        event::metadata::send(&metadata);
    }

    Ok(())
}

/// Sets each of `entries`, a key, its value and its type, in the file metadata of node `node` of
/// `state`, keeping the other entries it holds, and returns the metadata the node holds after. The
/// metadata blob is written through `tracker` where one is given.
///
/// Safe to run concurrently for nodes sharing a file metadata block: a node whose metadata changed
/// while the new blob was written is read and set again.
pub(crate) async fn set_node_entries(
    repository: &Arc<RepositoryContext>,
    state: &State,
    node: NodeID,
    entries: &[(&[u8], &[u8], MetadataType)],
    tracker: Option<Arc<WriteTracker>>,
) -> Result<Metadata, SetError> {
    let metadata_node = node::node_to_file_metadata(node);
    let metadata_block_index = NodeFileMetadataBlock::index(metadata_node);
    let metadata_node_index = NodeFileMetadata::index(metadata_node);

    let metadata_block = state
        .block_file_metadata(repository.clone(), metadata_block_index)
        .await
        .forward_any::<SetError>("Failed to deserialize metadata block")?;

    loop {
        let metadata_hash = metadata_block.read().node(metadata_node_index).metadata;

        let mut metadata = if metadata_hash.is_zero() {
            Metadata::new()
        } else {
            Metadata::deserialize(repository.clone(), metadata_hash)
                .await
                .forward::<SetError>("Failed to deserialize metadata")?
        };

        for (key, value, format) in entries {
            metadata
                .set(key, value, *format)
                .forward::<SetError>("Failed to set metadata")?;
        }

        let metadata_hash_updated = metadata
            .serialize_with_tracker(repository.clone(), tracker.clone())
            .await
            .forward::<SetError>("Failed to write metadata")?;

        let dirtied = {
            let mut block_writer = metadata_block.write();
            let node = block_writer.node(metadata_node_index);

            if node.metadata != metadata_hash {
                // Something else modified the node metadata while we were
                // serializing the data, need to loop and redo the operation
                continue;
            }

            if node.metadata != metadata_hash_updated {
                node.metadata = metadata_hash_updated;

                block_writer.mark_dirty()
            } else {
                false
            }
        };

        if dirtied {
            state.block_file_metadata_modified(metadata_block, metadata_block_index);
        }

        return Ok(metadata);
    }
}

/// The address each binary value's payload was stored at, `None` where the value stands for
/// itself, and empty where none of them is binary.
///
/// A binary value names a file, and the same file whatever path it is set on, so its payload is
/// stored once here rather than once per path. Storing it here also keeps the read out of the
/// per-path tasks: a filesystem holds one operation at a time, and those tasks run concurrently.
async fn binary_payload_addresses(
    repository: &Arc<RepositoryContext>,
    values: &[&[u8]],
    formats: &[MetadataType],
) -> Result<Vec<Option<Address>>, SetError> {
    if !formats.contains(&MetadataType::Binary) {
        return Ok(Vec::new());
    }

    let mut addresses = Vec::with_capacity(formats.len());
    for (index, format) in formats.iter().enumerate() {
        addresses.push(match format {
            MetadataType::Binary => {
                Some(store_binary_payload::<SetError>(repository, values[index]).await?)
            }
            _ => None,
        });
    }
    Ok(addresses)
}

#[allow(clippy::too_many_arguments)]
pub async fn set_file(
    repository: Arc<RepositoryContext>,
    token: &RepositoryWriteToken,
    paths: &[&str],
    keys: &[&[u8]],
    values: &[&[u8]],
    formats: &[MetadataType],
    entries: &[u32],
) -> Result<(), SetError> {
    if paths.len() != entries.len() {
        return Err(InvalidArguments {
            reason: format!(
                "metadata requires one entry count per path (got {} paths, {} entry counts)",
                paths.len(),
                entries.len()
            ),
        }
        .into());
    }

    let total: usize = entries.iter().map(|count| *count as usize).sum();
    if total != keys.len() || total != values.len() || total != formats.len() {
        return Err(InvalidArguments {
            reason: format!(
                "metadata requires matching keys, values, and formats (entry counts sum to {total}, got {} keys, {} values, {} formats)",
                keys.len(),
                values.len(),
                formats.len()
            ),
        }
        .into());
    }

    let (state, current_revision) = load_staged(&repository).await?;

    let addresses = binary_payload_addresses(&repository, values, formats).await?;

    let events = paths.len() == 1; // Only if a single path is given.

    const MAX_TASK_COUNT: usize = 1000;

    // Nothing reaches the staged anchor until every task has succeeded, so a batch that fails on
    // one path, such as one inside a link, sets none of them.
    let mut offset = 0;
    let mut tasks = JoinSet::new();
    let mut dispatched = Ok(());
    for (index, path) in paths.iter().enumerate() {
        let count = entries[index] as usize;

        let repository = repository.clone();
        let state = state.clone();
        let path = (*path).to_string();
        let mut formats = formats[offset..offset + count].to_vec();

        let mut keys_vec = vec![];
        let mut values_vec = vec![];
        for i in 0..count {
            keys_vec.push(keys[offset + i].to_vec());
            match addresses.get(offset + i).and_then(Option::as_ref) {
                Some(address) => {
                    values_vec.push(address.as_bytes().to_vec());
                    formats[i] = MetadataType::Address;
                }
                None => values_vec.push(values[offset + i].to_vec()),
            }
        }

        lore_spawn!(tasks, {
            async move {
                set_file_task(
                    repository,
                    state,
                    &path,
                    &keys_vec,
                    &values_vec,
                    &formats,
                    events,
                )
                .await
            }
        });

        dispatched =
            lore_limit_drain_tasks!(tasks, MAX_TASK_COUNT, SetError::internal("task failed"));
        if dispatched.is_err() {
            break;
        }

        offset += count;
    }

    dispatched.and(lore_drain_tasks!(tasks, SetError::internal("task failed")))?;

    store_staged(&repository, token, &state, current_revision).await
}

/// The staged state of the instance of `repository`, and the revision its current anchor names.
pub(crate) async fn load_staged(
    repository: &Arc<RepositoryContext>,
) -> Result<(Arc<State>, Hash), SetError> {
    let (current_revision, _current_branch) = crate::instance::load_current_anchor(repository)
        .await
        .forward::<SetError>("Failed to deserialize current revision anchor")?;
    let staged_revision = crate::instance::load_staged_revision(repository)
        .await
        .ok()
        .flatten()
        .unwrap_or(current_revision);

    let state =
        state::State::deserialize_staged(repository.clone(), staged_revision, current_revision)
            .await
            .forward_any::<SetError>("Failed to deserialize state")?;
    Ok((state, current_revision))
}

/// Stores `state`, staged on `current_revision`, as the instance's staged revision where it holds
/// changes, and nothing otherwise.
pub(crate) async fn store_staged(
    repository: &Arc<RepositoryContext>,
    token: &RepositoryWriteToken,
    state: &Arc<State>,
    current_revision: Hash,
) -> Result<(), SetError> {
    if state.is_dirty() {
        state.reparent_onto(current_revision);

        let signature = state
            .serialize(repository.clone(), token)
            .await
            .forward_any::<SetError>("Failed to serialize revision state")?;

        crate::instance::store_staged_anchor(repository, signature)
            .await
            .forward::<SetError>("Failed to serialize staged revision anchor")?;
    }

    Ok(())
}
