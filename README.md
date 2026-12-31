# Offload

A minimalist, GNOME HIG–compliant desktop utility for importing photos and videos from mounted SD cards and USB-connected cameras (`io.github.ranjandas.Offload`).

Inspired by macOS Image Capture and built with **Rust** (`gtk4-rs` + `libadwaita-rs`), **Blueprint**, and **Meson**.

## Design Goals

- **Fast & low memory (<150 MB RSS):** Extracts only embedded JPEG previews from `.RAF`, `.NEF`, and TIFF-based RAW files — never performs full RAW demosaicing.
- **Zero database:** Stateless live destination checks for duplicate detection; atomic `*.part` → `sync_data()` → `mtime` → `rename()` imports with `BLAKE3` verification.
- **Safe delete-after-import:** Resets to OFF on every session and device switch, prompts for confirmation, and verifies full `BLAKE3` hashes before unlinking originals.
- **USB cameras & SD cards:** GIO removable drive detection and a mockable `gphoto2` CLI backend (verified target hardware: Nikon Zf and Fujifilm X-T4).

## Approved UI Mockup

Open `docs/mockup/index.html` in a browser to explore all five states in Adwaita Light and Dark themes.

## Development Setup

### OS Dependencies

```bash
# Arch Linux / Omarchy
sudo pacman -S gtk4 libadwaita libgphoto2 gphoto2 appstream desktop-file-utils python-gobject
```

### Workspace-Local Toolchain

Tooling is configured in `mise.toml` (ignored in git under `.tools/` and `.venv/`):

```bash
mise install
mise run setup-py-tools
```

Install `blueprint-compiler` into `.venv` if not already present on `PATH`, or install it via your OS package manager.

### Build & Verify

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
meson setup _build
meson compile -C _build
meson test -C _build
```

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
