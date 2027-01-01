Name:           offload
Version:        0.2.0
Release:        1%{?dist}
Summary:        Minimalist GNOME photo and video import utility

License:        GPL-3.0-or-later
URL:            https://github.com/Ranjandas/offload
Source0:        %{url}/archive/v%{version}/%{name}-%{version}.tar.gz

BuildRequires:  rust
BuildRequires:  cargo
BuildRequires:  meson
BuildRequires:  ninja-build
BuildRequires:  blueprint-compiler
BuildRequires:  gtk4-devel
BuildRequires:  libadwaita-devel >= 1.8
BuildRequires:  libgphoto2-devel
BuildRequires:  pkgconf-pkg-config
BuildRequires:  desktop-file-utils
BuildRequires:  libappstream-glib

Requires:       gphoto2
Recommends:     gvfs-gphoto2

%description
Offload is a minimalist, GNOME HIG-compliant desktop utility for importing
photos and videos from mounted SD cards and USB-connected cameras. It uses
embedded JPEG previews only (never performing full RAW demosaicing) and
verifies atomic copies with BLAKE3.

%prep
%autosetup -n %{name}-%{version}

%build
%meson
%meson_build

%install
%meson_install

%check
cargo test -p offload-core --offline || cargo test -p offload-core
desktop-file-validate %{buildroot}%{_datadir}/applications/io.github.ranjandas.Offload.desktop
appstream-util validate-relax --nonet %{buildroot}%{_datadir}/metainfo/io.github.ranjandas.Offload.metainfo.xml

%files
%license LICENSE
%doc README.md CHANGELOG.md
%{_bindir}/offload
%{_datadir}/applications/io.github.ranjandas.Offload.desktop
%{_datadir}/metainfo/io.github.ranjandas.Offload.metainfo.xml
%{_datadir}/glib-2.0/schemas/io.github.ranjandas.Offload.gschema.xml
%{_datadir}/icons/hicolor/scalable/apps/io.github.ranjandas.Offload.svg
%{_datadir}/icons/hicolor/symbolic/apps/io.github.ranjandas.Offload-symbolic.svg

%changelog
* Fri Jan 01 2027 Ranjandas <ranjandas@users.noreply.github.com> - 0.2.0-1
- Redesign the interface to follow the GNOME guidelines
- Fix wrong dates outside UTC, memory cards listed twice, and ignored preferences
- Require libadwaita 1.8 or later

* Fri Jan 01 2027 Ranjandas <ranjandas@users.noreply.github.com> - 0.1.1-1
- Add multi-arch (x86_64 and aarch64) Flatpak builds and self-hosted repo publishing

* Thu Dec 31 2026 Ranjandas <ranjandas@users.noreply.github.com> - 0.1.0-1
- Initial release packaging
