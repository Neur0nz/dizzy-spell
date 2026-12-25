# The .rpm for Fedora and its relatives, made from the programs as the release workflow built them
# (nothing is compiled here):
#
#   rpmbuild -bb packaging/linux/dizzy-spell.spec --define "ver 0.5.0" --define "src <folder>"
#
# <folder> is the unpacked tarball: the programs, dizzy-spell.desktop, icons/ and the licences.
%global debug_package %{nil}
%global _build_id_links none
# The files go in as they are: no stripping or compressing by the machine that packs them.
%global __os_install_post %{nil}
%global _binary_payload w19.zstdio

Name:           dizzy-spell
Version:        %{ver}
Release:        1
Summary:        Find any file by name the moment you type it
License:        MIT OR Apache-2.0
URL:            https://github.com/Neur0nz/dizzy-spell
ExclusiveArch:  x86_64
# The window loads these while running, so rpm cannot see that it needs them.
Requires:       libX11.so.6()(64bit) libX11-xcb.so.1()(64bit) libXcursor.so.1()(64bit)
Requires:       libXi.so.6()(64bit) libwayland-client.so.0()(64bit)
Requires:       libxkbcommon.so.0()(64bit) libxkbcommon-x11.so.0()(64bit)
Recommends:     vulkan-loader mesa-vulkan-drivers

%description
Dizzy Spell finds files and folders by name while you type, in a window (dizzy-spell) and in the
terminal (dizzy).

%install
mkdir -p %{buildroot}%{_bindir} %{buildroot}%{_datadir}/applications \
  %{buildroot}%{_datadir}/icons/hicolor/scalable/apps %{buildroot}%{_datadir}/licenses/%{name}
install -m 755 %{src}/dizzy %{src}/dizzy-spell %{buildroot}%{_bindir}/
install -m 644 %{src}/dizzy-spell.desktop %{buildroot}%{_datadir}/applications/
install -m 644 %{src}/LICENSE-MIT %{src}/LICENSE-APACHE %{src}/THIRD-PARTY-LICENSES.txt \
  %{buildroot}%{_datadir}/licenses/%{name}/
install -m 644 %{src}/icons/dizzy-spell.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/
for f in %{src}/icons/dizzy-spell-*.png; do
  s=${f##*-}; s=${s%.png}
  install -D -m 644 $f %{buildroot}%{_datadir}/icons/hicolor/${s}x${s}/apps/dizzy-spell.png
done

%files
%license %{_datadir}/licenses/%{name}/*
%{_bindir}/dizzy
%{_bindir}/dizzy-spell
%{_datadir}/applications/dizzy-spell.desktop
%{_datadir}/icons/hicolor/*/apps/dizzy-spell.*
