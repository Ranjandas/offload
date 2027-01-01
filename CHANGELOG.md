# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.1] - 2027-01-01

### Changed
- Added multi-arch (`x86_64` and `aarch64`) Flatpak builds and automatic publishing to `flatpak.ranjandas.me`.
- Updated installation documentation to use the self-hosted Flatpak repository.

## [0.1.0] - 2026-12-31

### Added
- **Devices & Backends:** GIO removable drive detection and scanning for SD cards, plus a persistent in-process `libgphoto2` backend (with GVFS auto-unmount helper) and `gphoto2` CLI backend for USB-connected cameras.
- **Fast Previews & Thumbnails:** Seek-based embedded JPEG preview and EXIF extraction for RAW files (no full RAW demosaicing), bounded LRU thumbnail cache, cancellable worker pool, and lazy serialized PTP thumbnail fetching for USB cameras.
- **Safe Stateless Importing:** Subfolder templates, stateless live duplicate detection, atomic BLAKE3-verified imports, and safe delete-after-import (resets off per session and device switch, with confirmation and full hash verification).
- **GNOME HIG UI:** `AdwNavigationSplitView` shell with `AdwSpinner` scanning page, virtualized `GridView`/`ListView` with badges, dynamic per-device file-type filter popover, bottom `ActionBar` with options/progress/banners, `AdwPreferencesDialog`, GSettings-backed per-camera presets, and brand/scalable/symbolic icons.
- **Packaging & Docs:** Meson build, desktop/AppStream/GSchema metadata, Flatpak manifest, RPM spec, CI/release/docs GitHub Actions workflows, and mdBook documentation site.

### Fixed
- Wrapped the scanning `StackPage` correctly and cached filter/texture lookups for smoother UI updates.
- Added a camera disconnect button and cleared view state cleanly on device removal.
- Rendered cached thumbnails immediately and cancelled off-screen thumbnail fetches.
- Handled `gphoto2` KB sizes, `thumb_` prefix, and PTP serialization.
- Excluded already-imported items from the "Import Selected" count and constrained the Filter popover width.

[Unreleased]: https://github.com/Ranjandas/offload/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/Ranjandas/offload/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/Ranjandas/offload/releases/tag/v0.1.0
