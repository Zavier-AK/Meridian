# site

`./deploy.sh TARGET_DIR` copies `site/` into a new numbered release under
`TARGET_DIR/releases/` and points `TARGET_DIR/current` at it.

`./deploy.sh --dry-run TARGET_DIR` prints each command prefixed with `DRY-RUN: `
and changes nothing.
