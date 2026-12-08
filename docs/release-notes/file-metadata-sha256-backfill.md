---
type: feature
---

- `lore`: `lore file metadata sha256 [paths]...` records the SHA-256 of files committed before
  commits recorded it, so a FUSE instance can serve their `user.sha256` attribute. Each file whose
  metadata holds no SHA-256 for its current content gets one, computed from the stored content.
  Files changed locally and links are skipped. The records are staged: commit them with
  `lore commit --force` unless other changes are staged, since file metadata alone leaves the
  tree's hash unchanged, then push. It reports how many files it recorded, already had a record
  and skipped, and with `--dry-run` records nothing. The C API runs it as
  `lore_file_metadata_sha256`, which reports through the new `LORE_EVENT_METADATA_SHA256` event.
