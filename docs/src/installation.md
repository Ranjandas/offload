# Installation

## Flatpak

Add the self-hosted Flatpak repository and install Offload:

```bash
flatpak remote-add --if-not-exists ranjandas https://flatpak.ranjandas.me/ranjandas.flatpakrepo
flatpak install ranjandas io.github.ranjandas.Offload
flatpak run io.github.ranjandas.Offload
```

Updates are picked up automatically when you run:

```bash
flatpak update
```

For building from source during development, see the [README](https://github.com/Ranjandas/offload#development-setup).
