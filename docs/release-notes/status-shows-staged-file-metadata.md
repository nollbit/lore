---
type: fix
---

- `lore`: Fixed `lore status` showing nothing staged after `lore file metadata set` or
  `lore file metadata sha256` on unchanged files, while `lore commit` commits that metadata. Each
  such file is listed under the staged changes as `M <path> (metadata)`, and its status event sets
  the new `flag_metadata` field (`flagMetadata` in JSON output).
