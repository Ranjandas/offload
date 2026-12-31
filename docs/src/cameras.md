# Supported Cameras & SD Cards

Offload is designed to be camera-agnostic. It works with **any** removable SD card or storage volume mounted by your desktop, and **any** USB camera supported by `libgphoto2` / `gphoto2`.

> **Tested hardware:** Development and manual testing have primarily used the **Nikon Zf** and **Fujifilm X-T4** (both SD card and USB via `gphoto2`). Because Offload relies on standard GIO volume monitoring and `libgphoto2`, other cameras and RAW formats should work out of the box — if you hit any camera-specific quirks, please open an issue.

## SD Cards & Removable Storage

- Detected automatically via `gio::VolumeMonitor`.
- When a volume contains a `DCIM/` directory, Offload scans `DCIM/` by default.
- Hidden and system directories (`.Trash-*`, `.Spotlight-*`, `System Volume Information`) are skipped automatically.
- Use **Open Folder…** (`Ctrl+O`) to import from any local directory recursively.

## USB Cameras (`libgphoto2`)

Any camera supported by `libgphoto2` appears automatically under **Cameras (USB)** in the sidebar behind Offload's `Device` trait:

- **Automatic discovery:** Offload runs `libgphoto2` auto-detection on a background thread at startup, whenever `gphoto2://` or `mtp://` mounts change, and periodically every few seconds. Polling pauses automatically while a camera scan or import is active so USB transfers are never interrupted.
- **Persistent PTP session:** Just like macOS Image Capture, digiKam, and Shotwell, Offload opens **one** persistent USB PTP session per camera and closes it cleanly via `gp_camera_exit()` on device switch or window close.
- **GVFS auto-unmount:** Before claiming a USB camera, Offload automatically unmounts any active `gvfs-gphoto2` or `mtp://` mounts holding the USB interface. If another application keeps the device locked, Offload displays a banner with a **Retry** action.
- **Instant scroll-back & lazy thumbnails:** Previously fetched thumbnails are served straight from the in-memory LRU cache on bind (never queued behind slow USB transfers), off-screen thumbnail requests are cancelled on scroll-away, and uncached previews are fetched directly into memory on a dedicated single-worker queue — with zero temporary files.
- **Atomic verified imports:** Full files stream directly to disk via `gp_file_new_from_fd` into Offload's `.<name>.part` + `sync_data()` + **BLAKE3** verification pipeline.
- Check whether your OS sees the camera by running `gphoto2 --auto-detect`.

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
