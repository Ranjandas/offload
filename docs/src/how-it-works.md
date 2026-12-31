# How It Works

## Embedded JPEG Previews vs. RAW Decoding

Many Linux photo apps spike to gigabytes of RAM because they invoke full parallel RAW demosaicing (`libraw`) just to draw small thumbnails. Offload **never** decodes RAW sensor data:

- **`.RAF` (Fujifilm RAW)**: Reads the embedded JPEG offset and length directly from the `FUJIFILMCCD-RAW` header and seeks straight to those bytes.
- **TIFF-based RAWs** (`.NEF`, `.ARW`, `.CR2`, `.DNG`, `.ORF`, `.RW2`, `.PEF`, `.SRW`): Walks TIFF IFD0, `SubIFDs`, and `ExifIFD` with cycle/depth/size guards to pick the largest embedded JPEG preview.
- **Video (`.MOV`, `.MP4`)**: Shows a lightweight placeholder badge in MVP.
- **USB cameras (`gphoto2`)**: Detects cameras via `gphoto2 --auto-detect` in the background (pausing during active scans/imports), unmounts competing `gphoto2://` / `mtp://` GVFS mounts before claiming the port, and fetches thumbnails lazily on a dedicated single-worker queue guarded by a per-camera mutex. Because `gphoto2 --get-thumbnail` prepends `thumb_` to `--filename`, Offload resolves the saved path from `Saving file as <path>`, caches the JPEG bytes, and removes temp files immediately.

## Atomic Imports & Delete Safety

1. Streams source bytes into a hidden `.<name>.part` file in the destination folder while computing the **BLAKE3** hash in-flight.
2. Calls `sync_data()` to flush data to storage.
3. Preserves source `mtime`.
4. Atomically renames `*.part` to the final filename.

**Delete after import** resets to **OFF** on every session and device switch, always prompts for confirmation, and only unlinks the source after verifying the synced destination file exists, matches byte size, and matches the full **BLAKE3** digest.

## Stateless Duplicate Detection

There is no photo library database. **Hide Imported** checks whether each item's resolved destination path already exists on disk with a matching byte size. During import in **Skip** mode, matching `(filename, size)` collisions are confirmed with `BLAKE3` — differing content is automatically renamed instead of overwritten or skipped.
