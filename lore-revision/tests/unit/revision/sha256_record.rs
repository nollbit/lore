// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT

//! A commit records, in the file metadata of each file whose content it writes, the SHA-256 of
//! that content and the hash of the content address it was computed from.

use std::str::FromStr;
use std::sync::Arc;

use lore_base::types::Hash;
use lore_revision::metadata;
use lore_revision::metadata::Metadata;
use lore_revision::metadata::MetadataType;
use lore_revision::node::Node;
use lore_revision::node::NodeFileMetadata;
use lore_revision::node::NodeFileMetadataBlock;
use lore_revision::node::node_to_file_metadata;
use zerocopy::IntoBytes;

use super::instance::Edit;
use super::instance::Instance;
use super::instance::commit;
use super::instance::commit_edits;
use super::instance::create_branch;
use super::instance::current;
use super::instance::merge_branch;
use super::instance::revision_state;
use super::instance::run;
use super::instance::stage;
use super::instance::switch_to;
use super::instance::write;

const TREE: [&str; 2] = ["Top.txt", "Dir/a.txt"];

fn sha256(hex: &str) -> Hash {
    Hash::from_str(hex).expect("A SHA-256 in hex")
}

/// The node `revision` holds at `path` and its file metadata.
async fn file_metadata(instance: &Instance, revision: Hash, path: &str) -> (Node, Metadata) {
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
    assert!(!metadata_hash.is_zero(), "{path} holds no file metadata");
    let metadata = Metadata::deserialize(repository, metadata_hash)
        .await
        .expect("Failed to read the metadata blob");
    (node, metadata)
}

/// Asserts that `revision` records `digest` as the SHA-256 of the file at `path`, bound to the
/// node's content address.
async fn assert_recorded(instance: &Instance, revision: Hash, path: &str, digest: Hash) {
    let (node, metadata) = file_metadata(instance, revision, path).await;
    assert_eq!(
        metadata
            .get_typed(metadata::SHA256)
            .expect("lore.sha256 is recorded"),
        (digest.as_bytes(), MetadataType::Hash),
        "{path}"
    );
    assert_eq!(
        metadata
            .get_typed(metadata::SHA256_OF)
            .expect("lore.sha256-of is recorded"),
        (node.address.hash.as_bytes(), MetadataType::Hash),
        "{path}"
    );
    assert_eq!(
        metadata::sha256::recorded_for(&metadata, node.address.hash),
        Some(digest)
    );
}

/// A committed file records the SHA-256 of its content, bound to its content address.
#[tokio::test(flavor = "multi_thread")]
async fn a_committed_file_records_the_sha256_of_its_content() {
    run(
        "a_committed_file_records_the_sha256_of_its_content",
        &TREE,
        |instance| async move {
            let revision = current(&instance).await;
            assert_recorded(
                &instance,
                revision,
                "Top.txt",
                sha256("3828efe47465a5c1e183cfed86f32820615e3104d5acddbd6d41185a8f9a3d58"),
            )
            .await;
        },
    )
    .await;
}

/// Changing a file's content and committing it records the SHA-256 of the new content, bound to the
/// new address, and an empty file records the SHA-256 of no bytes.
#[tokio::test(flavor = "multi_thread")]
async fn a_modified_file_records_the_sha256_of_its_new_content() {
    run(
        "a_modified_file_records_the_sha256_of_its_new_content",
        &TREE,
        |instance| async move {
            let first = commit_edits(&instance, &[Edit::Write("Top.txt", "first")], "First").await;
            assert_recorded(
                &instance,
                first,
                "Top.txt",
                sha256("a7937b64b8caa58f03721bb6bacf5c78cb235febe0e70b1b84cd99541461a08e"),
            )
            .await;

            let second = commit_edits(
                &instance,
                &[
                    Edit::Write("Top.txt", "second"),
                    Edit::Write("Dir/a.txt", ""),
                ],
                "Second",
            )
            .await;
            assert_ne!(
                file_metadata(&instance, first, "Top.txt").await.0.address,
                file_metadata(&instance, second, "Top.txt").await.0.address
            );
            assert_recorded(
                &instance,
                second,
                "Top.txt",
                sha256("16367aacb67a4a017c8da8ab95682ccb390863780f7114dda0a0e0c55644c7c4"),
            )
            .await;
            assert_recorded(
                &instance,
                second,
                "Dir/a.txt",
                sha256("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
            )
            .await;
        },
    )
    .await;
}

/// A file larger than one fragment, stored as several, records the SHA-256 of all of its content.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_of_several_fragments_records_the_sha256_of_all_its_content() {
    run(
        "a_file_of_several_fragments_records_the_sha256_of_all_its_content",
        &TREE,
        |instance| async move {
            let mut state = 0x9e37_79b9_7f4a_7c15_u64;
            let content: Vec<u8> = (0..lore_base::types::FRAGMENT_SIZE_THRESHOLD * 5 + 123)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    state as u8
                })
                .collect();
            crate::helper::test_file_write(&instance.path.join("Large.bin"), &content);
            stage(&instance, &instance.path).await;
            let revision = commit(&instance, "Large")
                .await
                .expect("The commit succeeds");

            let mut digest = Hash::default();
            digest
                .data_mut()
                .copy_from_slice(ring::digest::digest(&ring::digest::SHA256, &content).as_ref());
            assert_recorded(&instance, revision, "Large.bin", digest).await;
        },
    )
    .await;
}

/// A file's other metadata entries are kept when the commit records its SHA-256.
#[tokio::test(flavor = "multi_thread")]
async fn recording_the_sha256_keeps_the_files_other_metadata() {
    run(
        "recording_the_sha256_keeps_the_files_other_metadata",
        &TREE,
        |instance| async move {
            write(&instance, "Top.txt", "first");
            stage(&instance, &instance.path).await;
            let path = instance.path.join("Top.txt");
            metadata::set::set_file(
                instance.repository.clone(),
                &instance.write_token,
                &[path.to_str().expect("A UTF-8 path")],
                &[b"owner"],
                &[b"feature"],
                &[MetadataType::String],
                &[1],
            )
            .await
            .expect("Failed to set the file metadata");
            let first = commit(&instance, "First")
                .await
                .expect("The commit succeeds");

            let second =
                commit_edits(&instance, &[Edit::Write("Top.txt", "second")], "Second").await;

            for (revision, digest) in [
                (
                    first,
                    "a7937b64b8caa58f03721bb6bacf5c78cb235febe0e70b1b84cd99541461a08e",
                ),
                (
                    second,
                    "16367aacb67a4a017c8da8ab95682ccb390863780f7114dda0a0e0c55644c7c4",
                ),
            ] {
                assert_recorded(&instance, revision, "Top.txt", sha256(digest)).await;
                let (_, metadata) = file_metadata(&instance, revision, "Top.txt").await;
                assert_eq!(
                    metadata.get_string("owner").expect("owner is kept"),
                    "feature"
                );
            }
        },
    )
    .await;
}

/// A merge taking a file's content from the branch merged onto and its metadata from the branch
/// merged in records the SHA-256 of the content it takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_merge_taking_content_from_the_other_side_records_its_sha256() {
    run(
        "a_merge_taking_content_from_the_other_side_records_its_sha256",
        &TREE,
        |instance| async move {
            create_branch(&instance, "feature").await;
            commit_edits(
                &instance,
                &[Edit::Move("Dir/a.txt", "Dir/z.txt")],
                "Feature",
            )
            .await;
            switch_to(&instance, lore_revision::branch::DEFAULT_DEFAULT_NAME).await;
            commit_edits(&instance, &[Edit::Write("Dir/a.txt", "main")], "Main").await;
            assert!(
                merge_branch(&instance, "feature").await,
                "the merge committed"
            );
            let merged = current(&instance).await;
            assert_recorded(
                &instance,
                merged,
                "Dir/z.txt",
                sha256("0d6e4079e36703ebd37c00722f5891d28b0e2811dc114b129215123adcce3605"),
            )
            .await;
        },
    )
    .await;
}

/// A commit records the SHA-256 of content it writes without reading that content back: with
/// every get of the content's address refused by the store, a file of one fragment and a file of
/// several both commit and record the SHA-256 of what was written.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_records_the_sha256_without_reading_the_content_back() {
    run(
        "a_commit_records_the_sha256_without_reading_the_content_back",
        &TREE,
        |mut instance| async move {
            let small = b"written once".to_vec();
            let large: Vec<u8> = (0..lore_base::types::FRAGMENT_SIZE_THRESHOLD * 3 + 7)
                .map(|index| (index * 31 % 251) as u8)
                .collect();
            let store = crate::state::HoldingStore::over(instance.repository.immutable_store());
            instance.repository = Arc::new(instance.repository.with_immutable_store(store.clone()));
            let mut refused = Vec::new();
            for (path, content) in [("Small.txt", &small), ("Large.bin", &large)] {
                let file = instance.path.join(path);
                crate::helper::test_file_write(&file, content);
                let address = lore_revision::immutable::hash_file(
                    instance.repository.clone(),
                    &lore_storage::ContentSource::file(&file),
                )
                .await
                .expect("Failed to hash the file");
                store.refuse(address);
                refused.push(address);
            }
            stage(&instance, &instance.path).await;
            let revision = commit(&instance, "Written")
                .await
                .expect("The commit succeeds without reading the content back");

            for ((path, content), address) in [("Small.txt", &small), ("Large.bin", &large)]
                .into_iter()
                .zip(refused)
            {
                let (node, _) = file_metadata(&instance, revision, path).await;
                assert_eq!(node.address.hash, address, "{path} is stored where refused");
                let mut digest = Hash::default();
                digest
                    .data_mut()
                    .copy_from_slice(ring::digest::digest(&ring::digest::SHA256, content).as_ref());
                assert_recorded(&instance, revision, path, digest).await;
            }
        },
    )
    .await;
}

/// A commit whose file holds a metadata blob the store cannot find, as after a clone that cached
/// no file metadata, commits the file and leaves its record for other content, which is not read
/// as describing the new content.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_over_an_unreadable_metadata_blob_records_nothing() {
    run(
        "a_commit_over_an_unreadable_metadata_blob_records_nothing",
        &TREE,
        |mut instance| async move {
            let first = current(&instance).await;
            let repository = instance.repository.clone();
            let state = revision_state(&instance, first).await;
            let node_id = state
                .find_node_link(repository.clone(), "Top.txt")
                .await
                .expect("Failed to find the path")
                .node;
            let metadata_node = node_to_file_metadata(node_id);
            let blob = state
                .block_file_metadata(
                    repository.clone(),
                    NodeFileMetadataBlock::index(metadata_node),
                )
                .await
                .expect("Failed to read the file metadata")
                .read()
                .node(NodeFileMetadata::index(metadata_node))
                .metadata;
            assert!(!blob.is_zero(), "the first commit recorded Top.txt");

            let store = crate::state::HoldingStore::over(repository.immutable_store());
            store.refuse(blob);
            instance.repository = Arc::new(repository.with_immutable_store(store));

            let second =
                commit_edits(&instance, &[Edit::Write("Top.txt", "second")], "Second").await;
            let state = revision_state(&instance, second).await;
            let node_id = state
                .find_node_link(instance.repository.clone(), "Top.txt")
                .await
                .expect("Failed to find the path")
                .node;
            let node = state
                .node(instance.repository.clone(), node_id)
                .await
                .expect("Failed to read the node");
            assert_eq!(node.size, 6, "the new content is committed");
            let metadata_node = node_to_file_metadata(node_id);
            let kept = state
                .block_file_metadata(
                    instance.repository.clone(),
                    NodeFileMetadataBlock::index(metadata_node),
                )
                .await
                .expect("Failed to read the file metadata")
                .read()
                .node(NodeFileMetadata::index(metadata_node))
                .metadata;
            assert_eq!(kept, blob, "the unreadable blob is left as it was");
            let metadata = Metadata::deserialize(repository.clone(), blob)
                .await
                .expect("Failed to read the metadata blob");
            assert_eq!(
                metadata::sha256::recorded_for(&metadata, node.address.hash),
                None,
                "the record kept is not read as describing the new content"
            );
        },
    )
    .await;
}
