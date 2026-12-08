// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT

//! A backfill records, in the staged file metadata of each file whose metadata records no SHA-256
//! for its content address, the SHA-256 of the stored content, for the next commit to carry.

use std::sync::Arc;

use lore_base::runtime::LORE_CONTEXT;
use lore_base::types::Hash;
use lore_revision::commit::CommitError;
use lore_revision::immutable;
use lore_revision::interface::ExecutionContext;
use lore_revision::interface::LoreGlobalArgs;
use lore_revision::metadata;
use lore_revision::metadata::Metadata;
use lore_revision::metadata::MetadataType;
use lore_revision::metadata::sha256::LoreMetadataSha256EventData;
use lore_revision::node::NodeFileMetadata;
use lore_revision::node::NodeFileMetadataBlock;
use lore_revision::node::node_to_file_metadata;
use lore_revision::relay::EventDispatcher;
use zerocopy::IntoBytes;

use super::instance::Edit;
use super::instance::Instance;
use super::instance::cherry_pick;
use super::instance::commit;
use super::instance::commit_edits;
use super::instance::create_branch;
use super::instance::current;
use super::instance::merge_branch;
use super::instance::node_at;
use super::instance::revision_state;
use super::instance::run;
use super::instance::stage;
use super::instance::switch_to;
use super::instance::write;

const TREE: [&str; 2] = ["Top.txt", "Dir/a.txt"];

/// The SHA-256 the file metadata `revision` holds for `path` records for the file's content
/// address, `None` where it records none for it.
async fn recorded(instance: &Instance, revision: Hash, path: &str) -> Option<Hash> {
    let repository = instance.repository.clone();
    let state = revision_state(instance, revision).await;
    let node_id = state
        .find_node_link(repository.clone(), path)
        .await
        .expect("Failed to find the path")
        .node;
    let node = state
        .node(repository.clone(), node_id)
        .await
        .expect("Failed to read the node");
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
    metadata::sha256::recorded_for(&metadata, node.address.hash)
}

/// The revision the instance's staged anchor names, `None` where it names none.
async fn staged(instance: &Instance) -> Option<Hash> {
    lore_revision::instance::load_staged_revision(&instance.repository)
        .await
        .expect("The staged anchor reads")
}

/// Commits a revision in which `Top.txt` holds no file metadata and `Dir/a.txt` a record for other
/// content, as content committed before commits recorded the SHA-256 holds, and answers it.
async fn commit_without_records(instance: &Instance) -> Hash {
    metadata::clear::clear_file(
        instance.repository.clone(),
        &instance.write_token,
        instance
            .path
            .join("Top.txt")
            .to_str()
            .expect("A UTF-8 path")
            .to_string(),
    )
    .await
    .expect("Failed to clear the file metadata");
    metadata::set::set_file(
        instance.repository.clone(),
        &instance.write_token,
        &[instance
            .path
            .join("Dir/a.txt")
            .to_str()
            .expect("A UTF-8 path")],
        &[metadata::SHA256_OF.as_bytes()],
        &[Hash::from_u64(7).as_bytes()],
        &[MetadataType::Hash],
        &[1],
    )
    .await
    .expect("Failed to set the file metadata");
    let revision = commit(instance, "Without records")
        .await
        .expect("The commit succeeds");
    for path in TREE {
        assert_eq!(recorded(instance, revision, path).await, None, "{path}");
    }
    revision
}

/// Backfills under `paths`, relative to the working tree, every file where it is empty.
async fn backfill(instance: &Instance, paths: &[&str]) -> LoreMetadataSha256EventData {
    let paths: Vec<String> = paths
        .iter()
        .map(|path| {
            instance
                .path
                .join(path)
                .to_str()
                .expect("A UTF-8 path")
                .to_string()
        })
        .collect();
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    metadata::sha256::backfill(instance.repository.clone(), &instance.write_token, &paths)
        .await
        .expect("The backfill succeeds")
}

/// [`backfill`] of every file as a dry run.
async fn backfill_dry_run(instance: &Instance) -> LoreMetadataSha256EventData {
    let execution = Arc::new(ExecutionContext::new_client(
        LoreGlobalArgs {
            dry_run: 1,
            ..LoreGlobalArgs::default().set_offline()
        },
        EventDispatcher::no_dispatch(),
    ));
    LORE_CONTEXT.scope(execution, backfill(instance, &[])).await
}

fn counts(recorded: u64, present: u64, skipped: u64) -> LoreMetadataSha256EventData {
    LoreMetadataSha256EventData {
        recorded,
        present,
        skipped,
    }
}

/// Files committed without a valid record get the SHA-256 of their stored content, and the commit
/// after carries it without changing any file's content.
#[tokio::test(flavor = "multi_thread")]
async fn a_backfill_records_the_sha256_of_content_committed_without_one() {
    run(
        "a_backfill_records_the_sha256_of_content_committed_without_one",
        &TREE,
        |instance| async move {
            let before = commit_without_records(&instance).await;

            assert_eq!(backfill(&instance, &[]).await, counts(2, 0, 0));
            let after = commit(&instance, "Backfill")
                .await
                .expect("A commit of the records alone succeeds unforced");

            assert_ne!(before, after);
            for path in TREE {
                let node = node_at(&instance, after, path).await;
                assert_eq!(
                    node.address,
                    node_at(&instance, before, path).await.address,
                    "{path} keeps its content"
                );
                assert_eq!(
                    recorded(&instance, after, path).await,
                    Some(immutable::sha256(path.as_bytes())),
                    "{path}"
                );
            }
        },
    )
    .await;
}

/// A second backfill, staged or committed, finds every record in place and records nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_backfill_records_nothing() {
    run(
        "a_second_backfill_records_nothing",
        &TREE,
        |instance| async move {
            assert_eq!(
                backfill(&instance, &[]).await,
                counts(0, 2, 0),
                "a commit records every file it writes"
            );

            commit_without_records(&instance).await;
            assert_eq!(backfill(&instance, &[]).await, counts(2, 0, 0));
            assert_eq!(backfill(&instance, &[]).await, counts(0, 2, 0));
            commit(&instance, "Backfill")
                .await
                .expect("The commit succeeds");
            let staged_before = staged(&instance).await;
            assert_eq!(backfill(&instance, &[]).await, counts(0, 2, 0));
            assert_eq!(
                staged(&instance).await,
                staged_before,
                "a backfill that records nothing stages nothing"
            );
        },
    )
    .await;
}

/// A file changed and staged is skipped, and its commit records the SHA-256 of its new content
/// beside the backfilled records.
#[tokio::test(flavor = "multi_thread")]
async fn a_backfill_skips_locally_modified_files() {
    run(
        "a_backfill_skips_locally_modified_files",
        &TREE,
        |instance| async move {
            commit_without_records(&instance).await;
            write(&instance, "Top.txt", "changed");
            write(&instance, "New.txt", "new");
            stage(&instance, &instance.path).await;

            assert_eq!(backfill(&instance, &[]).await, counts(1, 0, 2));
            let revision = commit(&instance, "Changed")
                .await
                .expect("The commit succeeds");

            assert_eq!(
                recorded(&instance, revision, "Top.txt").await,
                Some(immutable::sha256(b"changed"))
            );
            assert_eq!(
                recorded(&instance, revision, "New.txt").await,
                Some(immutable::sha256(b"new"))
            );
            assert_eq!(
                recorded(&instance, revision, "Dir/a.txt").await,
                Some(immutable::sha256(b"Dir/a.txt"))
            );
        },
    )
    .await;
}

/// Paths limit a backfill to the files under them.
#[tokio::test(flavor = "multi_thread")]
async fn a_backfill_of_paths_records_only_under_them() {
    run(
        "a_backfill_of_paths_records_only_under_them",
        &TREE,
        |instance| async move {
            commit_without_records(&instance).await;

            assert_eq!(backfill(&instance, &["Dir"]).await, counts(1, 0, 0));
            let revision = commit(&instance, "Dir").await.expect("The commit succeeds");
            assert_eq!(recorded(&instance, revision, "Top.txt").await, None);
            assert_eq!(
                recorded(&instance, revision, "Dir/a.txt").await,
                Some(immutable::sha256(b"Dir/a.txt"))
            );

            assert_eq!(backfill(&instance, &["Top.txt"]).await, counts(1, 0, 0));
            let revision = commit(&instance, "Top").await.expect("The commit succeeds");
            assert_eq!(
                recorded(&instance, revision, "Top.txt").await,
                Some(immutable::sha256(b"Top.txt"))
            );
        },
    )
    .await;
}

/// A dry run counts what it would record and stages nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_backfill_records_nothing() {
    run(
        "a_dry_run_backfill_records_nothing",
        &TREE,
        |instance| async move {
            let before = commit_without_records(&instance).await;
            let staged_before = staged(&instance).await;

            assert_eq!(backfill_dry_run(&instance).await, counts(2, 0, 0));
            assert_eq!(
                staged(&instance).await,
                staged_before,
                "a dry run stages nothing"
            );
            assert!(
                matches!(
                    commit(&instance, "Nothing").await,
                    Err(CommitError::NothingStaged(_))
                ),
                "a dry run leaves nothing to commit"
            );
            assert_eq!(current(&instance).await, before);
            assert_eq!(backfill(&instance, &[]).await, counts(2, 0, 0));
        },
    )
    .await;
}

/// A file whose record a later commit replaced keeps the new record; only the file left without
/// one is recorded.
#[tokio::test(flavor = "multi_thread")]
async fn a_backfill_keeps_records_commits_made() {
    run(
        "a_backfill_keeps_records_commits_made",
        &TREE,
        |instance| async move {
            commit_without_records(&instance).await;
            let revision =
                commit_edits(&instance, &[Edit::Write("Top.txt", "rewritten")], "Rewrite").await;
            assert_eq!(
                recorded(&instance, revision, "Top.txt").await,
                Some(immutable::sha256(b"rewritten"))
            );

            assert_eq!(backfill(&instance, &[]).await, counts(1, 1, 0));
        },
    )
    .await;
}

/// An empty file and a file of several fragments committed without records are both recorded, the
/// empty one with the SHA-256 of no bytes, and found in place by the backfill after.
#[tokio::test(flavor = "multi_thread")]
async fn a_backfill_records_empty_files_and_files_of_several_fragments() {
    run(
        "a_backfill_records_empty_files_and_files_of_several_fragments",
        &TREE,
        |instance| async move {
            let large: Vec<u8> = (0..lore_base::types::FRAGMENT_SIZE_THRESHOLD * 4 + 9)
                .map(|index| (index * 17 % 253) as u8)
                .collect();
            crate::helper::test_file_write(&instance.path.join("Large.bin"), &large);
            write(&instance, "Empty.txt", "");
            stage(&instance, &instance.path).await;
            commit(&instance, "Added")
                .await
                .expect("The commit succeeds");
            for path in ["Empty.txt", "Large.bin"] {
                metadata::clear::clear_file(
                    instance.repository.clone(),
                    &instance.write_token,
                    instance
                        .path
                        .join(path)
                        .to_str()
                        .expect("A UTF-8 path")
                        .to_string(),
                )
                .await
                .expect("Failed to clear the file metadata");
            }
            let before = commit(&instance, "Without records")
                .await
                .expect("The commit succeeds");
            assert_eq!(recorded(&instance, before, "Empty.txt").await, None);
            assert_eq!(recorded(&instance, before, "Large.bin").await, None);

            assert_eq!(backfill(&instance, &[]).await, counts(2, 2, 0));
            let after = commit(&instance, "Backfill")
                .await
                .expect("The commit succeeds");
            assert_eq!(
                recorded(&instance, after, "Empty.txt").await,
                Some(immutable::sha256(b""))
            );
            assert_eq!(
                recorded(&instance, after, "Large.bin").await,
                Some(immutable::sha256(&large))
            );
            assert_eq!(backfill(&instance, &[]).await, counts(0, 4, 0));
        },
    )
    .await;
}

/// Commits a backfill of the files committed without records on a branch `feature` made from the
/// main branch, then switches back to the main branch and commits `main` on it. Answers the
/// backfill's revision.
async fn backfill_on_a_branch(instance: &Instance, main: &[Edit]) -> Hash {
    commit_without_records(instance).await;
    create_branch(instance, "feature").await;
    assert_eq!(backfill(instance, &[]).await, counts(2, 0, 0));
    let backfilled = commit(instance, "Backfill")
        .await
        .expect("The commit succeeds");
    switch_to(instance, lore_revision::branch::DEFAULT_DEFAULT_NAME).await;
    commit_edits(instance, main, "Main").await;
    backfilled
}

/// A merge of a branch whose only change is a backfill, into a branch that changed another file,
/// carries the backfilled records, and keeps the record of a file the branch merged onto changed.
#[tokio::test(flavor = "multi_thread")]
async fn a_merge_carries_a_backfill_into_a_branch_that_changed_another_file() {
    run(
        "a_merge_carries_a_backfill_into_a_branch_that_changed_another_file",
        &TREE,
        |instance| async move {
            backfill_on_a_branch(&instance, &[Edit::Write("Other.txt", "main")]).await;
            assert!(
                merge_branch(&instance, "feature").await,
                "the merge committed"
            );
            let merged = current(&instance).await;
            for path in TREE {
                assert_eq!(
                    recorded(&instance, merged, path).await,
                    Some(immutable::sha256(path.as_bytes())),
                    "{path}"
                );
            }
            assert_eq!(
                recorded(&instance, merged, "Other.txt").await,
                Some(immutable::sha256(b"main"))
            );
        },
    )
    .await;
}

/// A merge of a backfill into a branch that changed one of the backfilled files keeps that file's
/// own content and record, and carries the others.
#[tokio::test(flavor = "multi_thread")]
async fn a_merge_of_a_backfill_keeps_the_record_of_a_file_the_target_changed() {
    run(
        "a_merge_of_a_backfill_keeps_the_record_of_a_file_the_target_changed",
        &TREE,
        |instance| async move {
            backfill_on_a_branch(&instance, &[Edit::Write("Top.txt", "main")]).await;
            assert!(
                merge_branch(&instance, "feature").await,
                "the merge committed"
            );
            let merged = current(&instance).await;
            assert_eq!(
                recorded(&instance, merged, "Top.txt").await,
                Some(immutable::sha256(b"main"))
            );
            assert_eq!(
                recorded(&instance, merged, "Dir/a.txt").await,
                Some(immutable::sha256(b"Dir/a.txt"))
            );
        },
    )
    .await;
}

/// A cherry-pick of a revision whose only change is a backfill carries the backfilled records.
#[tokio::test(flavor = "multi_thread")]
async fn a_cherry_pick_carries_a_backfill() {
    run(
        "a_cherry_pick_carries_a_backfill",
        &TREE,
        |instance| async move {
            let backfilled =
                backfill_on_a_branch(&instance, &[Edit::Write("Other.txt", "main")]).await;
            let picked = cherry_pick(&instance, backfilled, "Picked").await;
            for path in TREE {
                assert_eq!(
                    recorded(&instance, picked, path).await,
                    Some(immutable::sha256(path.as_bytes())),
                    "{path}"
                );
            }
        },
    )
    .await;
}
