// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT

//! Status reports a file whose metadata alone is staged as a staged change of its own, and an
//! instance with nothing staged as clean.

use std::sync::Arc;

use lore_base::runtime::LORE_CONTEXT;
use lore_revision::event::LoreEvent;
use lore_revision::interface::ExecutionContext;
use lore_revision::interface::LoreEventCallback;
use lore_revision::interface::LoreFileAction;
use lore_revision::interface::LoreGlobalArgs;
use lore_revision::relay::EventDispatcher;
use lore_revision::repository::status::LoreRepositoryStatusFileEventData;
use lore_revision::repository::status::StatusOptions;
use lore_revision::repository::status::status_boxed;
use lore_revision::util::path::RelativePath;

use super::instance::Instance;
use super::instance::commit;
use super::instance::run;
use super::instance::stage;
use super::instance::write;
use super::metadata_only_commit::set_owner;

const TREE: [&str; 3] = ["Top.txt", "Dir/a.txt", "Dir/b.txt"];

/// Each file change a status of `paths`, or of the whole tree for `None`, reports, by path.
async fn status_files(
    instance: &Instance,
    paths: Option<&[&str]>,
) -> Vec<LoreRepositoryStatusFileEventData> {
    let files = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let captured = files.clone();
    let callback: LoreEventCallback = Some(Box::new(move |event| {
        if let LoreEvent::RepositoryStatusFile(data) = event {
            captured.lock().push(data.clone());
        }
    }));
    let execution = Arc::new(ExecutionContext::new_client_with_user_id(
        LoreGlobalArgs::default().set_offline(),
        EventDispatcher::new(callback),
        "operator@example.com".to_string(),
    ));
    let paths = paths.map(|paths| {
        paths
            .iter()
            .map(|path| RelativePath::new_from_initial_path(path).expect("A valid path"))
            .collect()
    });
    LORE_CONTEXT
        .scope(
            execution.clone(),
            status_boxed(
                instance.repository.clone(),
                paths,
                StatusOptions {
                    staged: true,
                    scan: false,
                    check_dirty: false,
                    reset: false,
                    sync_point: false,
                    revision_only: false,
                    count: false,
                },
            ),
        )
        .await
        .expect("The status succeeds");
    execution.dispatcher.drain().await;
    let mut files = std::mem::take(&mut *files.lock());
    files.sort_by(|a, b| a.path.as_str().cmp(b.path.as_str()));
    files
}

/// The path, action and staged and metadata flags of each change in `files`.
fn summary(files: &[LoreRepositoryStatusFileEventData]) -> Vec<(&str, LoreFileAction, bool, bool)> {
    files
        .iter()
        .map(|file| {
            (
                file.path.as_str(),
                file.action,
                file.flag_staged != 0,
                file.flag_metadata != 0,
            )
        })
        .collect()
}

/// Metadata staged on unchanged files is reported as a staged change of each, and once committed,
/// or set again to the value committed, the instance reports clean.
#[tokio::test(flavor = "multi_thread")]
async fn staged_file_metadata_alone_is_reported_until_committed() {
    run(
        "staged_file_metadata_alone_is_reported_until_committed",
        &TREE,
        |instance| async move {
            assert!(status_files(&instance, None).await.is_empty());

            set_owner(&instance, "Dir/a.txt", "feature").await;
            set_owner(&instance, "Top.txt", "feature").await;
            assert_eq!(
                summary(&status_files(&instance, None).await),
                [
                    ("Dir/a.txt", LoreFileAction::Keep, true, true),
                    ("Top.txt", LoreFileAction::Keep, true, true),
                ]
            );

            commit(&instance, "Owner")
                .await
                .expect("The commit succeeds");
            assert!(status_files(&instance, None).await.is_empty());

            set_owner(&instance, "Dir/a.txt", "feature").await;
            assert!(status_files(&instance, None).await.is_empty());
        },
    )
    .await;
}

/// A status of some paths reports the staged metadata of the files below them only, matching
/// their case as the tree's own paths do.
#[tokio::test(flavor = "multi_thread")]
async fn staged_file_metadata_is_reported_below_the_paths_asked_for() {
    run(
        "staged_file_metadata_is_reported_below_the_paths_asked_for",
        &TREE,
        |instance| async move {
            set_owner(&instance, "Dir/a.txt", "feature").await;
            set_owner(&instance, "Top.txt", "feature").await;

            assert_eq!(
                summary(&status_files(&instance, Some(&["dir"])).await),
                [("Dir/a.txt", LoreFileAction::Keep, true, true)]
            );
            assert_eq!(
                summary(&status_files(&instance, Some(&["Top.txt"])).await),
                [("Top.txt", LoreFileAction::Keep, true, true)]
            );
            assert!(
                status_files(&instance, Some(&["Dir/b.txt"]))
                    .await
                    .is_empty()
            );
        },
    )
    .await;
}

/// A file whose content and metadata are both staged is reported once, as the change of its
/// content.
#[tokio::test(flavor = "multi_thread")]
async fn a_staged_edit_with_staged_metadata_is_reported_once() {
    run(
        "a_staged_edit_with_staged_metadata_is_reported_once",
        &TREE,
        |instance| async move {
            write(&instance, "Top.txt", "edited");
            stage(&instance, &instance.path).await;
            set_owner(&instance, "Top.txt", "feature").await;
            set_owner(&instance, "Dir/b.txt", "feature").await;

            assert_eq!(
                summary(&status_files(&instance, None).await),
                [
                    ("Dir/b.txt", LoreFileAction::Keep, true, true),
                    ("Top.txt", LoreFileAction::Keep, true, false),
                ]
            );
        },
    )
    .await;
}
