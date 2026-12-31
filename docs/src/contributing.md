# Contributing & Architecture

## Workspace Layout

- `crates/core` (`offload-core`): Pure Rust library with **zero** GTK/GLib dependencies.
  - `device.rs` — `Device` trait, `LocalDevice`, RAW+JPEG pairing, sidecars
  - `camera_gphoto.rs` — mockable `gphoto2` CLI backend
  - `preview.rs` — seek-based `.RAF` / `.NEF` / TIFF / JPEG preview & EXIF extractor
  - `cache.rs` — bounded LRU memory/disk thumbnail cache & worker pool (`min(num_cpus, 4)`)
  - `templates.rs` — subfolder templates & stateless duplicate check
  - `importer.rs` — atomic `BLAKE3`-verified importer & delete safety
- `crates/app` (`offload`): GTK4 + Libadwaita UI with Blueprint (`.blp`) definitions.

## Running Checks

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
meson compile -C _build
meson test -C _build
```

## Adding a New Preview Format

1. Add a seek-based parser in `crates/core/src/preview.rs` (bounded by `MAX_PREVIEW_BYTES`).
2. Add a synthetic minimal header fixture unit test in `preview::tests`.
3. Never load full RAW files into memory or introduce full sensor demosaicing.
