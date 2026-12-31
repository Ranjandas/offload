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
