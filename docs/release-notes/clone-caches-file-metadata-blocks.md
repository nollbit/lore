---
type: improvement
---

- `lore-revision`: every clone that writes its files caches the file metadata blocks of the cloned
  revision and of the revisions its links pin, a sync those of the revision it syncs to and its
  links, and `lore link add` and `lore layer add`, and a layer's sync, those of the revision they
  materialize, so staging and committing work offline after any of them. Only a clone given
  `--offline` or `--cache` fails where it cannot cache them; any other clone reads a block it could
  not cache from the remote when a command needs it. Every revision holds file metadata blocks now
  that commits record each file's SHA-256, so offline work after a plain clone needed the remote
  even for a repository's first revision.
