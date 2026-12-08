// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT

//! A commit of staged file metadata alone, which leaves the tree's root hash as it was, commits
//! without `--force`, while a commit with nothing changed is still refused.

use lore_base::types::Hash;
use lore_revision::branch;
use lore_revision::branch::BranchLatestStatus;
use lore_revision::commit::CommitError;
use lore_revision::metadata;
use lore_revision::metadata::Metadata;
use lore_revision::metadata::MetadataType;
use lore_revision::node::NodeFileMetadata;
use lore_revision::node::NodeFileMetadataBlock;
use lore_revision::node::node_to_file_metadata;

use super::instance::Edit;
use super::instance::Instance;
use super::instance::commit;
use super::instance::commit_edits;
use super::instance::current;
use super::instance::revision_state;
use super::instance::run;
use super::instance::stage;

const TREE: [&str; 2] = ["Top.txt", "Dir/a.txt"];

/// Stages `owner` = `value` in the file metadata of `path`.
pub(super) async fn set_owner(instance: &Instance, path: &str, value: &str) {
    metadata::set::set_file(
        instance.repository.clone(),
        &instance.write_token,
        &[instance.path.join(path).to_str().expect("A UTF-8 path")],
        &[b"owner"],
        &[value.as_bytes()],
        &[MetadataType::String],
        &[1],
    )
    .await
    .expect("Failed to set the file metadata");
}

/// The `owner` the file metadata `revision` holds for `path` records, `None` where it records
/// none.
async fn owner(instance: &Instance, revision: Hash, path: &str) -> Option<String> {
    let repository = instance.repository.clone();
    let state = revision_state(instance, revision).await;
    let node_id = state
        .find_node_link(repository.clone(), path)
        .await
        .expect("Failed to find the path")
        .node;
    let metadata_node = node_to_file_metadata(node_id);
    let metadata_hash = state
        .block_file_metadata(
            repository.clone(),
            NodeFileMetadataBlock::index(metadata_node),
        )
        .await
        .expect("Failed to read the file metadata")
        .read()
        .node(NodeFileMetadata::index(metadata_node))
        .metadata;
    if metadata_hash.is_zero() {
        return None;
    }
    let metadata = Metadata::deserialize(repository, metadata_hash)
        .await
        .expect("Failed to read the metadata blob");
    metadata.get_string("owner").ok().map(str::to_string)
}

fn is_nothing_staged(result: &Result<Hash, CommitError>) -> bool {
    matches!(result, Err(CommitError::NothingStaged(_)))
}

/// File metadata staged on an unchanged file commits as a revision of its own, which holds it.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_of_file_metadata_alone_needs_no_force() {
    run(
        "a_commit_of_file_metadata_alone_needs_no_force",
        &TREE,
        |instance| async move {
            let before = current(&instance).await;
            set_owner(&instance, "Dir/a.txt", "feature").await;

            let after = commit(&instance, "Owner")
                .await
                .expect("A commit of file metadata alone succeeds");

            assert_ne!(after, before);
            assert_eq!(current(&instance).await, after);
            assert_eq!(owner(&instance, before, "Dir/a.txt").await, None);
            assert_eq!(
                owner(&instance, after, "Dir/a.txt").await.as_deref(),
                Some("feature")
            );
            assert_eq!(owner(&instance, after, "Top.txt").await, None);

            set_owner(&instance, "Dir/a.txt", "other").await;
            let changed = commit(&instance, "Owner again")
                .await
                .expect("A commit changing file metadata alone succeeds");
            assert_eq!(
                owner(&instance, changed, "Dir/a.txt").await.as_deref(),
                Some("other")
            );
        },
    )
    .await;
}

/// A commit with nothing staged, with an unchanged tree staged, or with file metadata set to what
/// it already holds, is refused as empty.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_with_nothing_changed_is_still_refused() {
    run(
        "a_commit_with_nothing_changed_is_still_refused",
        &TREE,
        |instance| async move {
            let before = current(&instance).await;
            assert!(is_nothing_staged(&commit(&instance, "Nothing").await));

            stage(&instance, &instance.path).await;
            assert!(is_nothing_staged(&commit(&instance, "Unchanged").await));

            set_owner(&instance, "Top.txt", "feature").await;
            let owned = commit(&instance, "Owner")
                .await
                .expect("The commit succeeds");
            set_owner(&instance, "Top.txt", "feature").await;
            assert!(is_nothing_staged(&commit(&instance, "Same owner").await));

            let edited = commit_edits(&instance, &[Edit::Write("Top.txt", "edited")], "Edit").await;
            assert!(is_nothing_staged(&commit(&instance, "After edit").await));
            assert_ne!(owned, before);
            assert_ne!(edited, owned);
            assert_eq!(current(&instance).await, edited);
        },
    )
    .await;
}

/// A commit of file metadata alone onto a branch whose latest moved past the instance's revision
/// is refused as one with tree changes is.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_of_file_metadata_alone_onto_an_advanced_branch_is_refused() {
    run(
        "a_commit_of_file_metadata_alone_onto_an_advanced_branch_is_refused",
        &TREE,
        |instance| async move {
            let first = current(&instance).await;
            let second =
                commit_edits(&instance, &[Edit::Write("Top.txt", "second")], "Second").await;
            branch::store_latest(
                instance.repository.clone(),
                instance.main,
                second,
                first,
                BranchLatestStatus::Divergent,
            )
            .await
            .expect("Failed to move the branch");
            set_owner(&instance, "Dir/a.txt", "feature").await;

            let error = commit(&instance, "Owner")
                .await
                .expect_err("The branch moved past the instance's revision");
            assert!(
                error.is_branch_advanced(),
                "Expected BranchAdvanced, got {error}"
            );
            assert_eq!(current(&instance).await, second);
        },
    )
    .await;
}
