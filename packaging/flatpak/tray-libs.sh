#!/bin/sh
# The tray's library for the Flatpak, into OUT, for x86_64 and aarch64:
#
#   packaging/flatpak/tray-libs.sh OUT
#
# GNOME's runtime has no libayatana-appindicator, which the app loads when
# it shows a tray, so the Flatpak brings it, with the libraries it needs
# that the runtime lacks too. They are Ubuntu 22.04's own packages,
# unchanged: the system the app itself is built against. Runs in the
# clients' build image (packaging/Dockerfile installs them; GoReleaser runs
# this before it builds), where arm64's are in /sysroot/arm64.
# packaging/flatpak/build.sh packs what this leaves.
set -eu

out=${1:?where to put them, e.g. target-release/flatpak-libs}
libs="libayatana-appindicator3.so.1 libayatana-indicator3.so.7 libayatana-ido3-0.4.so.0 libdbusmenu-glib.so.4 libdbusmenu-gtk3.so.4"
packages="libayatana-appindicator3-1 libayatana-indicator3-7 libayatana-ido3-0.4-0 libdbusmenu-glib4 libdbusmenu-gtk3-4"

rm -rf "$out"
mkdir -p "$out/x86_64" "$out/aarch64" "$out/licenses"
for lib in $libs; do
  # The library and the name it is loaded by (a link to it).
  cp -a /usr/lib/x86_64-linux-gnu/"$lib"* "$out/x86_64/"
  cp -a /sysroot/arm64/usr/lib/aarch64-linux-gnu/"$lib"* "$out/aarch64/"
done

# Their licences: each package's own notice, the licences those name, and
# where their source is.
{
  echo "The tray's libraries in this Flatpak are Ubuntu 22.04's packages, unchanged:"
  echo
  for package in $packages; do
    cp "/usr/share/doc/$package/copyright" "$out/licenses/$package.copyright"
    dpkg-query -W -f '  ${Package} ${Version} (source: https://packages.ubuntu.com/source/jammy/${source:Package})\n' "$package"
  done
  echo
  echo "Each one's notice is beside this file, with the licences they name."
} > "$out/licenses/README"
for license in GPL-3 LGPL-2 LGPL-2.1 LGPL-3; do
  cp "/usr/share/common-licenses/$license" "$out/licenses/$license"
done
