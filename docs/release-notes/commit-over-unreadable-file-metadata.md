---
type: fix
---

- `lore-revision`: a commit over a file whose current file metadata cannot be read, locally or
  from a remote in reach, commits the file without recording its SHA-256. The record that file
  metadata holds is for other content and is not trusted; `lore file metadata sha256` records the
  new one.
