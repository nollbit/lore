// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT
//! A SHA-256 backfill in a clone, committed and pushed, reaches the server as file metadata of the
//! pushed revision.

use std::path::Path;

use lore::branch::LoreBranchPushArgs;
use lore::file::LoreFileMetadataSha256Args;
use lore::repository::LoreRepositoryCloneArgs;
use lore::revision::LoreRevisionCommitArgs;
use lore_base::test_util::TempDir;
use lore_base::types::Hash;
use lore_revision::immutable;
use lore_revision::interface::LoreArray;
use lore_revision::interface::LoreGlobalArgs;
use lore_revision::interface::LoreString;
use lore_revision::metadata::Metadata;
use lore_revision::metadata::sha256::recorded_for;
use lore_revision::node::NodeFileMetadata;
use lore_revision::node::NodeFileMetadataBlock;
use lore_revision::node::ROOT_NODE;
use lore_revision::node::node_to_file_metadata;
use lore_revision::repository::LoreSharedStoreMode;
use lore_revision::state::State;

use super::support::*;

/// The name of the one file the seeded revision holds, and the SHA-256 that revision `revision`
/// of `f`'s repository on the server records for it, `None` where it records none for its
/// content.
async fn recorded_on_server(f: &Fixture, revision: Hash) -> (String, Option<Hash>) {
    on_server(f, async |context| {
        let state = State::deserialize(context.clone(), revision)
            .await
            .expect("the server holds the revision");
        let root = state
            .node(context.clone(), ROOT_NODE)
            .await
            .expect("the root node");
        let file = root.child().expect("the revision holds a file");
        let node = state
            .node(context.clone(), file)
            .await
            .expect("the file node");
        let name = state
            .node_name_ref(context.clone(), file)
            .await
            .expect("the file's name")
            .to_string();
        let metadata_node = node_to_file_metadata(file);
        let metadata_hash = state
            .block_file_metadata(context.clone(), NodeFileMetadataBlock::index(metadata_node))
            .await
            .expect("the file metadata block")
            .read()
            .node(NodeFileMetadata::index(metadata_node))
            .metadata;
        if metadata_hash.is_zero() {
            return (name, None);
        }
        let metadata = Metadata::deserialize(context, metadata_hash)
            .await
            .expect("the server holds the metadata blob");
        (name, recorded_for(&metadata, node.address.hash))
    })
    .await
}

fn in_clone(dir: &Path) -> LoreGlobalArgs {
    LoreGlobalArgs {
        repository_path: dir.into(),
        ..graph_globals()
    }
}

/// Content committed without a SHA-256 record, backfilled in a clone, committed with `--force`, as
/// a change to file metadata alone needs, and pushed, holds the record on the server, bound to its
/// content address.
#[tokio::test]
async fn a_pushed_backfill_reaches_the_server() {
    let f = fixture().await;
    let seeded = seed_main(&f).await;
    let (name, before) = recorded_on_server(&f, seeded).await;
    assert_eq!(before, None, "the revision tree API records no SHA-256");

    let dir = TempDir::new("revision-graph-sha256-backfill-");
    events_of("cloning the repository", |callback| {
        lore::repository::clone(
            in_clone(dir.path()),
            LoreRepositoryCloneArgs {
                repository_url: LoreString::from(format!("{}/{}", f.url, f.repository).as_str()),
                use_shared_store: LoreSharedStoreMode::Disabled,
                ..Default::default()
            },
            callback,
        )
    })
    .await;
    let content = std::fs::read(dir.path().join(&name)).expect("the clone writes the file");

    let backfilled = events_of("backfilling", |callback| {
        lore::file::metadata_sha256(
            in_clone(dir.path()),
            LoreFileMetadataSha256Args {
                paths: LoreArray::default(),
            },
            callback,
        )
    })
    .await
    .into_iter()
    .find_map(|event| match event {
        lore_revision::event::LoreEvent::MetadataSha256(data) => Some(data),
        _ => None,
    })
    .expect("the backfill reports its counts");
    assert_eq!(
        (backfilled.recorded, backfilled.present, backfilled.skipped),
        (1, 0, 0)
    );

    events_of("committing", |callback| {
        lore::revision::commit(
            LoreGlobalArgs {
                force: 1,
                ..in_clone(dir.path())
            },
            LoreRevisionCommitArgs {
                message: LoreString::from("Record SHA-256"),
                ..Default::default()
            },
            callback,
        )
    })
    .await;
    events_of("pushing", |callback| {
        lore::branch::push(
            in_clone(dir.path()),
            LoreBranchPushArgs {
                branch: LoreString::default(),
                fast_forward_merge: 0,
            },
            callback,
        )
    })
    .await;

    let pushed = server_latest(&f, f.default_branch).await;
    assert_ne!(pushed, seeded, "the push publishes the backfill's commit");
    let (pushed_name, after) = recorded_on_server(&f, pushed).await;
    assert_eq!(pushed_name, name);
    assert_eq!(after, Some(immutable::sha256(&content)));
    f.close().await;
}
