# Offload

**Offload** (`io.github.ranjandas.Offload`) is a minimalist, GNOME HIG–compliant desktop utility for importing photos and videos from mounted SD cards and USB-connected cameras on Linux.

![Offload running in native GNOME Adwaita Light](../screenshots/offload-grid-light.png)

Inspired by **macOS Image Capture**, Offload focuses on one job and does it reliably:

- Browse large SD cards and USB cameras quickly with **embedded JPEG previews only** (zero full RAW decoding).
- Stay under **150 MB RSS** even on 1,000+ RAW+JPEG cards.
- Import safely with atomic `*.part` → `sync_data()` → `mtime` → `rename()` writes and **BLAKE3** verification.
- Detect duplicates **statelessly** against the chosen destination folder (no photo library database).
- Pair `RAW+JPEG` shots together and carry `.XMP`/`.WAV`/`.THM` sidecars automatically.
