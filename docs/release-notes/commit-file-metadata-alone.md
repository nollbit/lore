---
type: improvement
---

- `lore-revision`: `lore commit` commits staged file metadata on files whose content is unchanged,
  such as from `lore file metadata set` or `lore file metadata sha256`, without `--force`. It used
  to refuse such a commit as having nothing staged. A commit with nothing changed is still
  refused.
