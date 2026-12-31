# Contributing to Offload

Thank you for contributing to Offload (`io.github.ranjandas.Offload`).

## Repository Layout

- `crates/core` (`offload-core`): Pure Rust library with **zero** GTK/GLib dependencies.
- `crates/app` (`offload`): GTK4 + Libadwaita frontend with Blueprint (`.blp`) UI definitions.
- `data/`: Desktop entry, AppStream MetaInfo, and GSettings schema.
- `docs/mockup/`: Approved Phase 0 interactive Adwaita mockup.

## Quality Gates

Before opening a pull request or closing an issue, run:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
meson setup _build   # first time only
meson compile -C _build
meson test -C _build
```

## Conventions

- Use **Conventional Commits** (`feat:`, `fix:`, `docs:`, `chore:`, `test:`) and reference issue numbers (`Closes #N`).
- Never introduce full RAW decoding (`libraw` or demosaicing) into thumbnail/browsing paths.
- Keep `crates/core` free of GUI dependencies so unit tests run quickly without a display server.
