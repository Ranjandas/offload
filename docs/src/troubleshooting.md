# Troubleshooting

## Camera Is Locked / Busy (GVFS)

On many desktops, `gvfs-gphoto2` automatically mounts USB cameras and holds the USB interface lock. If you see a **Camera busy** banner:

1. Close any file manager windows or photo apps accessing the camera.
2. Click **Retry** in the banner.
3. You can also unmount manually with:

```bash
gio mount -u gphoto2://...
```

## Enabling Debug Logs

Run Offload with `RUST_LOG=debug` to capture structured diagnostic logs when filing a bug report:

```bash
RUST_LOG=debug offload
```

## Clearing the Thumbnail Cache

Open **Preferences** (`Ctrl+,`) → **Thumbnail Cache** → **Clear Cache**, or delete `~/.cache/offload/thumbnails`.
