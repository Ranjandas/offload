# Installation

## Flatpak (Flathub)

```bash
flatpak install flathub io.github.ranjandas.Offload
flatpak run io.github.ranjandas.Offload
```

## Fedora Copr (RPM)

```bash
sudo dnf copr enable ranjandas/offload
sudo dnf install offload
```

## Arch Linux / Build From Source

Install the runtime/system dependencies:

```bash
sudo pacman -S gtk4 libadwaita libgphoto2 gphoto2 appstream desktop-file-utils python-gobject
```

Set up the workspace-local toolchain and build with Meson:

```bash
mise install
mise run setup-py-tools
meson setup _build
meson compile -C _build
meson test -C _build
```
