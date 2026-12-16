#!/bin/sh
# Pack the desktop app's Flatpak (md.notekpr.Notekpr) from what the release
# build made, for x86_64 and aarch64, into OUT:
#
#   packaging/flatpak/build.sh OUT
#
# Nothing is compiled here: the app is the one GoReleaser built for the
# packages (dist/clients, against Ubuntu 22.04's WebKitGTK; GNOME's runtime
# brings a newer one), and the tray's library, which the runtime lacks, is
# Ubuntu 22.04's own (target-release/flatpak-libs, which
# packaging/flatpak/tray-libs.sh fills during that build). OUT gets a folder
# per architecture (what the Flatpak holds) and repo/, a Flatpak repository
# with both on the branch apps are installed from (stable).
#
# Needs flatpak and appstreamcli; no runtime or SDK. FLATPAK_GNOME is the
# GNOME runtime's version (the Taskfile's).
set -eu
cd "$(dirname "$0")/../.."

out=${1:?where to build, e.g. target-release/flatpak}
gnome=${FLATPAK_GNOME:?the GNOME runtime version, from the Taskfile}
app=md.notekpr.Notekpr
dist=dist/clients
libs=target-release/flatpak-libs

for tool in flatpak appstreamcli; do
  command -v "$tool" >/dev/null || { echo "$tool is missing, which packing the Flatpak needs" >&2; exit 1; }
done
[ -f "$dist/metadata.json" ] || { echo "No build in $dist: task build:clients makes it" >&2; exit 1; }
# The version and the commit GoReleaser built; the release's date is the commit's.
field() { sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p" "$dist/metadata.json"; }
version=$(field version)
date=$(git log -1 --format=%cs "$(field commit)")
[ -n "$version" ] && [ -n "$date" ] || { echo "$dist/metadata.json names no version or commit" >&2; exit 1; }

rm -rf "$out"
mkdir -p "$out"
for arch in x86_64 aarch64; do
  binary=$dist/desktop_$arch-unknown-linux-gnu/notekpr-desktop
  [ -f "$binary" ] || { echo "No $binary: task build:clients makes it" >&2; exit 1; }
  [ -e "$libs/$arch/libayatana-appindicator3.so.1" ] || { echo "No tray library in $libs/$arch: task build:clients puts it there" >&2; exit 1; }

  dir=$out/$arch
  files=$dir/files
  mkdir -p "$files/lib" "$dir/var"
  cat > "$dir/metadata" <<END
[Application]
name=$app
runtime=org.gnome.Platform/$arch/$gnome
sdk=org.gnome.Sdk/$arch/$gnome
END

  install -Dm755 "$binary" "$files/bin/notekpr-desktop"
  # The tray's library (the app loads it when it shows a tray) and what it needs.
  cp -a "$libs/$arch/." "$files/lib/"
  install -Dm644 packaging/desktop/$app.desktop "$files/share/applications/$app.desktop"
  mkdir -p "$files/share/metainfo"
  sed -e "s/@VERSION@/$version/" -e "s/@DATE@/$date/" \
    packaging/desktop/$app.metainfo.xml > "$files/share/metainfo/$app.metainfo.xml"
  icons=$files/share/icons/hicolor
  install -Dm644 crates/desktop/icons/32x32.png "$icons/32x32/apps/$app.png"
  install -Dm644 crates/desktop/icons/128x128.png "$icons/128x128/apps/$app.png"
  install -Dm644 crates/desktop/icons/128x128@2x.png "$icons/256x256/apps/$app.png"
  install -Dm644 crates/desktop/icons/icon.png "$icons/512x512/apps/$app.png"
  install -Dm644 crates/web/static/favicon.svg "$icons/scalable/apps/$app.svg"
  # notekpr's licence, the notices of everyone else's code in it
  # (scripts/licenses.py), and the tray libraries' own.
  licenses=$files/share/licenses/$app
  install -Dm644 LICENSE "$licenses/notekpr-desktop/LICENSE"
  install -Dm644 docs/licenses.md "$licenses/notekpr-desktop/THIRD_PARTY_LICENSES.md"
  mkdir -p "$licenses/tray"
  cp "$libs/licenses/"* "$licenses/tray/"

  # The store page as software centres read it (AppStream's catalogue),
  # which the repository gathers from each build.
  appstreamcli compose --image-format=png --prefix=/ --origin="$app" --components="$app" \
    --result-root="$files" --data-dir="$files/share/app-info/xmls" \
    --icons-dir="$files/share/app-info/icons/flatpak" "$files" > "$dir/appstream.log" 2>&1 || {
    cat "$dir/appstream.log" >&2
    exit 1
  }

  flatpak build-finish "$dir" --command=notekpr-desktop \
    --share=ipc --socket=wayland --socket=fallback-x11 --device=dri \
    `# Its server, and the sign-in coming back to it over a loopback address.` \
    --share=network \
    `# The tray (a StatusNotifierItem).` \
    --talk-name=org.kde.StatusNotifierWatcher \
    `# Notifications of mentions (crates/desktop/src/notify.rs).` \
    --talk-name=org.freedesktop.Notifications \
    `# The Markdown folder, wherever one picks it, kept in sync both ways while` \
    `# the app runs; exports and attachments saved into Downloads.` \
    --filesystem=home > /dev/null
  flatpak build-export --arch="$arch" "$out/repo" "$dir" stable > /dev/null
done
echo "The Flatpak of $version for x86_64 and aarch64 is in $out"
