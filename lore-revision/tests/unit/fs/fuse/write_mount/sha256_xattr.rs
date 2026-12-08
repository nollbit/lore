// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT
//! GETXATTR of `user.sha256`: a store-served file answers the SHA-256 its file metadata records
//! for its content, and anything else `ENODATA`; with the attribute off, every name answers
//! `ENOSYS`.

use lore_revision::fs::fuse::filesystem::SHA256_XATTR;
use lore_revision::lore::RepositoryId;
use lore_revision::metadata::Metadata;
use lore_revision::metadata::MetadataType;
use lore_revision::node::NodeFileMetadata;
use lore_revision::node::NodeFileMetadataBlock;
use lore_revision::node::node_to_file_metadata;
use zerocopy::IntoBytes as _;

use super::*;

fn sha256(content: &[u8]) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA256, content)
        .as_ref()
        .to_vec()
}

/// The value of `name` on inode `ino`, read into a buffer of the largest attribute size.
async fn getxattr(fs: &FuseFilesystem, ino: u64, name: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut out = vec![0_u8; 65536];
    let n = fs.getxattr(&request(), ino, name, &mut out).await?;
    out.truncate(n);
    Ok(out)
}

/// A provider over `instance` serving `user.sha256`.
async fn serving(instance: &Instance) -> Arc<FuseFilesystem> {
    let fs = provider(instance).await;
    fs.set_sha256_xattr(true);
    fs
}

/// A committed file answers the SHA-256 of its content, again from the provider's cache, and an
/// empty one the SHA-256 of no bytes.
#[tokio::test(flavor = "multi_thread")]
async fn a_committed_file_answers_the_sha256_of_its_content() {
    let big = pattern(3 << 20, 9);
    let instance = Instance::new(&[
        ("dir/a.txt", b"alpha"),
        ("big.bin", &big),
        ("empty.txt", b""),
    ])
    .await;
    LORE_CONTEXT
        .scope(fuse_fixture::setup_test_execution(), async {
            let fs = serving(&instance).await;
            let dir = lookup(&fs, ROOT_INO, "dir").await.expect("dir");
            let a = lookup(&fs, dir, "a.txt").await.expect("a.txt");
            let big_ino = lookup(&fs, ROOT_INO, "big.bin").await.expect("big.bin");
            let empty = lookup(&fs, ROOT_INO, "empty.txt").await.expect("empty.txt");

            for _ in 0..2 {
                assert_eq!(getxattr(&fs, a, SHA256_XATTR).await, Ok(sha256(b"alpha")));
            }
            assert_eq!(getxattr(&fs, big_ino, SHA256_XATTR).await, Ok(sha256(&big)));
            assert_eq!(getxattr(&fs, empty, SHA256_XATTR).await, Ok(sha256(b"")));
        })
        .await;
}

/// A file whose bytes live under `write/`, created or a tracked file written, has no
/// `user.sha256`.
#[tokio::test(flavor = "multi_thread")]
async fn a_locally_written_file_has_no_sha256() {
    let instance = Instance::new(&[("a.txt", b"alpha")]).await;
    LORE_CONTEXT
        .scope(fuse_fixture::setup_test_execution(), async {
            let fs = serving(&instance).await;
            let created = create_with(&fs, ROOT_INO, "local.txt", b"local").await;
            let a = lookup(&fs, ROOT_INO, "a.txt").await.expect("a.txt");
            fs.write(&request(), a, 0, 0, b"ALPHA", 0)
                .await
                .expect("edit");

            assert_eq!(
                getxattr(&fs, created, SHA256_XATTR).await,
                Err(Errno::ENODATA)
            );
            assert_eq!(getxattr(&fs, a, SHA256_XATTR).await, Err(Errno::ENODATA));
        })
        .await;
}

/// Any other name, on a file or a directory, and `user.sha256` on a directory answer `ENODATA`.
#[tokio::test(flavor = "multi_thread")]
async fn other_names_and_directories_answer_enodata() {
    let instance = Instance::new(&[("dir/a.txt", b"alpha")]).await;
    LORE_CONTEXT
        .scope(fuse_fixture::setup_test_execution(), async {
            let fs = serving(&instance).await;
            let dir = lookup(&fs, ROOT_INO, "dir").await.expect("dir");
            let a = lookup(&fs, dir, "a.txt").await.expect("a.txt");

            for (ino, name) in [
                (a, &b"security.capability"[..]),
                (a, b"user.sha256sum"),
                (a, b"user.sha25"),
                (dir, SHA256_XATTR),
                (ROOT_INO, SHA256_XATTR),
            ] {
                assert_eq!(
                    getxattr(&fs, ino, name).await,
                    Err(Errno::ENODATA),
                    "{ino} {}",
                    String::from_utf8_lossy(name)
                );
            }
        })
        .await;
}

/// With the attribute off, as a provider starts, every name answers `ENOSYS`, which the kernel
/// keeps for the connection.
#[tokio::test(flavor = "multi_thread")]
async fn every_name_answers_enosys_while_the_attribute_is_off() {
    let instance = Instance::new(&[("a.txt", b"alpha")]).await;
    LORE_CONTEXT
        .scope(fuse_fixture::setup_test_execution(), async {
            let fs = provider(&instance).await;
            let a = lookup(&fs, ROOT_INO, "a.txt").await.expect("a.txt");

            assert!(!fs.sha256_xattr());
            for name in [SHA256_XATTR, b"security.capability"] {
                assert_eq!(getxattr(&fs, a, name).await, Err(Errno::ENOSYS));
            }
        })
        .await;
}

/// A file attached since the provider read its State, whose node holds no file metadata, has no
/// `user.sha256`.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_no_file_metadata_has_no_sha256() {
    let instance = Instance::new(&[("dir/a.txt", b"alpha")]).await;
    LORE_CONTEXT
        .scope(fuse_fixture::setup_test_execution(), async {
            let fs = serving(&instance).await;
            let dir = lookup(&fs, ROOT_INO, "dir").await.expect("dir");
            let dir_node = node_at(&instance, &fs, "dir").await;
            attach(&instance, &fs, dir_node, "new.txt").await;
            let new = lookup(&fs, dir, "new.txt").await.expect("new.txt");

            assert_eq!(getxattr(&fs, new, SHA256_XATTR).await, Err(Errno::ENODATA));
        })
        .await;
}

/// A file whose file metadata records a SHA-256 for other content than its own has no
/// `user.sha256`.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_for_other_content_answers_enodata() {
    let (immutable, mutable, execution) = fuse_fixture::test_store_create()
        .await
        .expect("test store creation must succeed");
    LORE_CONTEXT
        .scope(execution, async move {
            let instance = fuse_fixture::test_repository_create(
                immutable,
                mutable,
                RepositoryId::from(uuid::Uuid::now_v7()),
            )
            .await;
            let path = instance.path.join("a.txt");
            fuse_fixture::test_file_write(&path, b"alpha");
            fuse_fixture::test_commit_tree(&instance, "first").await;
            let other = Hash::from_u64(7);
            lore_revision::metadata::set::set_file(
                instance.repository.clone(),
                &instance.write_token,
                &[path.to_str().expect("a UTF-8 path")],
                &[lore_revision::metadata::SHA256_OF.as_bytes()],
                &[other.as_bytes()],
                &[MetadataType::Hash],
                &[1],
            )
            .await
            .expect("set lore.sha256-of");
            fuse_fixture::test_file_write(&instance.path.join("b.txt"), b"beta");
            let state = fuse_fixture::test_commit_tree(&instance, "forged").await;
            let node = state
                .find_node_link(instance.repository.clone(), "a.txt")
                .await
                .expect("a.txt")
                .node;
            let metadata_node = node_to_file_metadata(node);
            let metadata_hash = state
                .block_file_metadata(
                    instance.repository.clone(),
                    NodeFileMetadataBlock::index(metadata_node),
                )
                .await
                .expect("the file metadata block")
                .read()
                .node(NodeFileMetadata::index(metadata_node))
                .metadata;
            let metadata = Metadata::deserialize(instance.repository.clone(), metadata_hash)
                .await
                .expect("the metadata blob");
            assert_eq!(
                metadata
                    .get_typed(lore_revision::metadata::SHA256_OF)
                    .expect("lore.sha256-of is recorded"),
                (other.as_bytes(), MetadataType::Hash),
                "the revision holds the record for other content"
            );
            assert!(metadata.get_typed(lore_revision::metadata::SHA256).is_ok());
            let fs = FuseFilesystem::new(
                instance.repository.clone(),
                state,
                AttrContext::for_mounting_user(MAX_READ, BASE_TIME),
            )
            .await
            .expect("provider");
            fs.set_sha256_xattr(true);
            let a = lookup(&fs, ROOT_INO, "a.txt").await.expect("a.txt");

            assert_eq!(getxattr(&fs, a, SHA256_XATTR).await, Err(Errno::ENODATA));
        })
        .await;
}

/// Commits what is staged through `context`, which holds `token`, with `--force`, as a change to
/// file metadata alone needs; answers the stored revision.
async fn commit_forced_in(
    context: Arc<lore_revision::repository::RepositoryContext>,
    token: &lore_revision::repository::RepositoryWriteToken,
) -> Hash {
    use lore_revision::interface::ExecutionContext;
    use lore_revision::interface::LoreGlobalArgs;
    use lore_revision::relay::EventDispatcher;

    let execution = Arc::new(ExecutionContext::new_client_with_user_id(
        LoreGlobalArgs {
            force: 1,
            ..Default::default()
        },
        EventDispatcher::no_dispatch(),
        "test-user".to_string(),
    ));
    LORE_CONTEXT
        .scope(
            execution,
            lore_revision::commit::commit_boxed(
                context,
                token,
                lore_revision::commit::CommitOptions::new("commit file metadata".to_string()),
            ),
        )
        .await
        .expect("the forced commit succeeds")
}

/// Through an instance whose filesystem is the provider, a backfill records the SHA-256 of a file
/// committed with a record for other content, and a provider over the commit after answers it.
#[tokio::test(flavor = "multi_thread")]
async fn a_backfill_through_the_provider_is_answered_once_committed() {
    let instance = Instance::new(&[("a.txt", b"alpha"), ("dir/b.txt", b"beta")]).await;
    let token =
        lore_revision::repository::RepositoryWriteToken::acquire(&instance.fixture.path).await;
    let path = instance.fixture.path.join("a.txt");

    let fs = serving(&instance).await;
    let context = instance.command_context(&fs, Some(token.share()));
    LORE_CONTEXT
        .scope(
            fuse_fixture::setup_test_execution(),
            lore_revision::metadata::set::set_file(
                context.clone(),
                &token,
                &[path.to_str().expect("a UTF-8 path")],
                &[lore_revision::metadata::SHA256_OF.as_bytes()],
                &[Hash::from_u64(7).as_bytes()],
                &[MetadataType::Hash],
                &[1],
            ),
        )
        .await
        .expect("set lore.sha256-of");
    let forged = commit_forced_in(context, &token).await;

    let fs = provider_at(&instance, forged).await;
    fs.set_sha256_xattr(true);
    let context = instance.command_context(&fs, Some(token.share()));
    LORE_CONTEXT
        .scope(fuse_fixture::setup_test_execution(), async {
            let a = lookup(&fs, ROOT_INO, "a.txt").await.expect("a.txt");
            assert_eq!(getxattr(&fs, a, SHA256_XATTR).await, Err(Errno::ENODATA));
        })
        .await;

    let counts = LORE_CONTEXT
        .scope(
            fuse_fixture::setup_test_execution(),
            lore_revision::metadata::sha256::backfill(context.clone(), &token, &[]),
        )
        .await
        .expect("the backfill succeeds");
    assert_eq!((counts.recorded, counts.present, counts.skipped), (1, 1, 0));
    let backfilled = commit_forced_in(context, &token).await;
    assert_ne!(backfilled, forged);

    LORE_CONTEXT
        .scope(fuse_fixture::setup_test_execution(), async {
            let remounted = provider_at(&instance, backfilled).await;
            remounted.set_sha256_xattr(true);
            let a = lookup(&remounted, ROOT_INO, "a.txt").await.expect("a.txt");
            assert_eq!(
                getxattr(&remounted, a, SHA256_XATTR).await,
                Ok(sha256(b"alpha"))
            );
        })
        .await;
}

mod needs_fuse {
    use super::*;

    /// Through a mount serving the attribute, `getxattr(2)` of `user.sha256` on a committed file
    /// reads the 32 bytes of its SHA-256, a size probe reads 32, and a locally written file and
    /// another name have no such attribute.
    #[tokio::test(flavor = "multi_thread")]
    async fn getxattr_on_a_mounted_file_reads_its_sha256() {
        skip_without_fuse!();
        let instance = Instance::new(&[("dir/a.txt", b"alpha")]).await;
        let m = instance
            .mount_serving(instance.fixture.state.clone(), true)
            .await;
        let root = m.root.clone();

        let (value, probe, local, other) = blocking(move || {
            let get = |path: &Path, name: &str, len: usize| -> Result<(usize, Vec<u8>), i32> {
                let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
                    .expect("a path without NUL");
                let name = std::ffi::CString::new(name).expect("a name without NUL");
                let mut out = vec![0_u8; len];
                // SAFETY: both strings are NUL-terminated and `out` holds `len` bytes.
                let n = unsafe {
                    libc::getxattr(
                        path.as_ptr(),
                        name.as_ptr(),
                        out.as_mut_ptr().cast(),
                        out.len(),
                    )
                };
                if n < 0 {
                    return Err(std::io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or_default());
                }
                let n = n as usize;
                out.truncate(n);
                Ok((n, out))
            };
            let a = root.join("dir/a.txt");
            std::fs::write(root.join("local.txt"), b"local").expect("write local.txt");
            (
                get(&a, "user.sha256", 64).map(|(_, value)| value),
                get(&a, "user.sha256", 0).map(|(size, _)| size),
                get(&root.join("local.txt"), "user.sha256", 64),
                get(&a, "user.other", 64),
            )
        })
        .await;

        assert_eq!(value, Ok(sha256(b"alpha")));
        assert_eq!(probe, Ok(32));
        assert_eq!(local, Err(libc::ENODATA));
        assert_eq!(other, Err(libc::ENODATA));
        m.unmount().await;
    }
}
