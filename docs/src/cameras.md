# Supported Cameras & SD Cards

Offload is designed to be camera-agnostic. It works with **any** removable SD card or storage volume mounted by your desktop, and **any** USB camera supported by `libgphoto2` / `gphoto2`.

> **Tested hardware:** Development and manual testing have primarily used the **Nikon Zf** and **Fujifilm X-T4** (both SD card and USB via `gphoto2`). Because Offload relies on standard GIO volume monitoring and `libgphoto2`, other cameras and RAW formats should work out of the box — if you hit any camera-specific quirks, please open an issue.

## SD Cards & Removable Storage

- Detected automatically via `gio::VolumeMonitor`.
- When a volume contains a `DCIM/` directory, Offload scans `DCIM/` by default.
- Hidden and system directories (`.Trash-*`, `.Spotlight-*`, `System Volume Information`) are skipped automatically.
- Use **Open Folder…** (`Ctrl+O`) to import from any local directory recursively.

## USB Cameras (`gphoto2`)

Any camera supported by `libgphoto2` / `gphoto2` appears automatically under **Cameras (USB)** in the sidebar behind Offload's `Device` trait:

- **Automatic discovery:** Offload runs `gphoto2 --auto-detect` on a background thread at startup, whenever `gphoto2://` or `mtp://` mounts change, and periodically every few seconds. Polling pauses automatically while a camera scan or import is active so USB transfers are never interrupted.
- **GVFS auto-unmount:** Before scanning a USB camera, Offload automatically unmounts any active `gvfs-gphoto2` or `mtp://` mounts holding the USB interface. If another application keeps the device locked, Offload displays a banner with a **Retry** action.
- **Accurate file sizes & RAW+JPEG pairing:** Parses `gphoto2 --list-files` size units (`KB`/`MB`/`GB` and raw bytes) and groups matching RAW, JPEG, and sidecar files per folder.
- **Serialized lazy thumbnails:** Because PTP is single-threaded per camera, Offload serializes camera CLI calls per port and fetches thumbnails on a dedicated single-worker queue (preferring the paired JPEG when present). Results are stored in the bounded memory and disk thumbnail cache and cancelled immediately when switching devices or starting an import.
- **Atomic verified imports:** USB camera transfers run through the same `.<name>.part` + `sync_data()` + **BLAKE3** verification pipeline as SD cards and local folders.
- Check whether your OS and `gphoto2` see the camera by running `gphoto2 --auto-detect`.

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
| Primary Camera | `PRIMARY_SD, My Camera` | `~/Pictures/Primary` |
| Travel Camera | `TRAVEL_CARD, Compact` | `~/Pictures/Travel` |
| Video Card | `VIDEO_SD` | `~/Videos/Imports` |

> Tip: For USB cameras, run `gphoto2 --auto-detect` to check the exact model string reported by your camera. For SD cards, check the volume label shown in the Offload sidebar.
