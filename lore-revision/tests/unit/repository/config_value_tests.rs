// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT
use lore_revision::repository::RepositoryConfig;
use lore_revision::repository::VfsConfig;
use lore_revision::repository::VfsType;

fn config_with(vfs_type: Option<VfsType>) -> RepositoryConfig {
    RepositoryConfig {
        vfs: vfs_type.map(|vfs_type| VfsConfig {
            vfs_type,
            ..VfsConfig::default()
        }),
        ..RepositoryConfig::default()
    }
}

/// A FUSE instance's `vfs.sha256_xattr` reads back as it was set, and as `false` before it is.
#[test]
fn sha256_xattr_set_on_a_fuse_config_reads_back() {
    let mut config = config_with(Some(VfsType::Fuse));
    assert_eq!(config.value("vfs.sha256_xattr").as_deref(), Some("false"));
    for value in ["true", "false", "true"] {
        config
            .set_value("vfs.sha256_xattr", value)
            .expect("A FUSE config takes the attribute");
        assert_eq!(config.value("vfs.sha256_xattr").as_deref(), Some(value));
        assert_eq!(config.vfs_sha256_xattr(), value == "true");
    }
}

/// `vfs.sha256_xattr` is refused on a config with no VFS or another VFS, and for a value other
/// than `true` or `false`, leaving the setting off.
#[test]
fn sha256_xattr_is_refused_off_fuse_and_for_other_values() {
    for vfs_type in [None, Some(VfsType::None), Some(VfsType::Swfs)] {
        let mut config = config_with(vfs_type);
        assert!(config.set_value("vfs.sha256_xattr", "true").is_err());
        assert!(!config.vfs_sha256_xattr());
    }
    let mut config = config_with(Some(VfsType::Fuse));
    for value in ["yes", "1", "", "TRUE"] {
        assert!(
            config.set_value("vfs.sha256_xattr", value).is_err(),
            "{value}"
        );
        assert!(!config.vfs_sha256_xattr());
    }
}

/// Only `vfs.sha256_xattr` can be set, and only the keys `get` names can be read.
#[test]
fn other_keys_are_refused() {
    let mut config = config_with(Some(VfsType::Fuse));
    for key in ["remote_url", "identity", "vfs.base_time", "unknown"] {
        assert!(config.set_value(key, "true").is_err(), "{key}");
    }
    assert_eq!(config.value("unknown"), None);
    assert_eq!(config.value("remote_url").as_deref(), Some(""));
}
