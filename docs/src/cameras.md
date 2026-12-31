# Supported Cameras & SD Cards

## Target Verified Hardware

| Camera | Format | SD Card | USB (gphoto2) |
| :--- | :--- | :--- | :--- |
| **Nikon Zf** | `.NEF` / `.JPG` / `.MOV` | Supported | Supported (via `gphoto2`) |
| **Fujifilm X-T4** | `.RAF` / `.JPG` / `.MOV` | Supported | Supported (via `gphoto2`) |

## SD Cards & Removable Storage

- Detected automatically via `gio::VolumeMonitor`.
- When a volume contains a `DCIM/` directory, Offload scans `DCIM/` by default.
- Hidden and system directories (`.Trash-*`, `.Spotlight-*`, `System Volume Information`) are skipped automatically.
- Use **Open Folder…** (`Ctrl+O`) to import from any local directory recursively.

## USB Cameras (`gphoto2`)

Any camera supported by `libgphoto2` / `gphoto2` is exposed behind Offload's `Device` trait:

- Thumbnails are fetched lazily and sequentially for visible items only (PTP is single-threaded per camera) and cached on disk.
- Check if your camera is detected by running `gphoto2 --auto-detect`.

## Per-Camera Presets

Offload does not ship hardcoded camera presets by default. Instead, configure your own rules in **Preferences → Per-Camera Presets** (stored in GSettings under `camera-presets`).

Each preset has:

- **Preset Name** — label shown in Preferences and the **Quick Presets** popover.
- **Match Pattern** — comma-separated, case-insensitive substrings matched against the camera's USB model name or SD card volume label.
- **Destination Folder** — root folder automatically selected when a matching device is chosen (non-matching devices fall back to your **Default Import Folder**).

When multiple presets match, the first matching preset in the list wins. Presets also appear directly in the import bar's **Quick Presets** menu alongside your default folder.

### Example Presets

| Preset Name | Match Pattern | Destination Folder |
| :--- | :--- | :--- |
| Nikon Zf | `Nikon Zf, NIKON_ZF` | `~/Pictures/ZF` |
| Fujifilm X-T4 | `Fujifilm X-T4, XT4_CARD` | `~/Pictures/X-T4` |
| Canon EOS R5 | `EOS R5, EOS_DIGITAL` | `~/Pictures/R5` |

> Tip: For USB cameras, run `gphoto2 --auto-detect` to check the exact model string reported by your camera. For SD cards, check the volume label shown in the Offload sidebar.
