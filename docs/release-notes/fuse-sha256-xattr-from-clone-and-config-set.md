---
type: feature
---

- `lore`: `lore clone --vfs fuse --vfs-sha256-xattr` makes a FUSE instance whose mount serves each
  file's SHA-256 as the `user.sha256` extended attribute from its first mount, and
  `lore repository config set vfs.sha256_xattr true|false` turns it on or off for an existing FUSE
  instance. The setting applies once the service mounts the instance again, as it does when it
  starts: run `lore service stop` outside the instance, and the next command mounts it.
  `lore repository config get` reads `vfs.sha256_xattr`, and refuses an unknown key as invalid
  arguments. The C API adds `lore_repository_config_set` and the `vfs_sha256_xattr` field of
  `lore_repository_clone_args_t`.
