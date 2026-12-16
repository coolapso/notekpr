#!/bin/sh
# The Homebrew formula (the CLI) and cask (the desktop app) of one release,
# from the templates beside this, as they go into the tap
# (https://github.com/coolapso/homebrew-tap):
#
#   OUT/Formula/notekpr-cli.rb     macOS (Apple Silicon) and Linux (amd64, arm64)
#   OUT/Casks/notekpr-desktop.rb   macOS (Apple Silicon)
#
#   packaging/homebrew/generate.sh VERSION SUMS OUT
#
# SUMS is a folder with the release's checksum lists (notekpr_checksums.txt,
# notekpr_macos_checksums.txt), which the files' SHA-256 sums are read from:
# what Homebrew downloads is then what the release holds.
# scripts/release-homebrew.sh publishes them; task test:homebrew checks them.
set -eu

usage="usage: packaging/homebrew/generate.sh VERSION SUMS OUT"
version=${1:?$usage}
sums=${2:?$usage}
out=${3:?$usage}
here=$(dirname "$0")

case $version in
  *[!0-9.]* | '') echo "generate.sh: '$version' isn't a release's version (1.2.3)" >&2; exit 1 ;;
esac

# The SHA-256 of a release file, from the lists.
sum() {
  found=$(cat "$sums"/notekpr_checksums.txt "$sums"/notekpr_macos_checksums.txt |
    awk -v name="$1" '$2 == name { print $1 }')
  case $found in
    *[!0-9a-f]* | '') echo "generate.sh: no checksum of $1 in $sums (or more than one)" >&2; return 1 ;;
  esac
  [ ${#found} = 64 ] || { echo "generate.sh: not a SHA-256 for $1 in $sums" >&2; return 1; }
  printf '%s' "$found"
}
cli_darwin_arm64=$(sum notekpr-cli_darwin_arm64.tar.gz)
cli_linux_amd64=$(sum notekpr-cli_linux_amd64.tar.gz)
cli_linux_arm64=$(sum notekpr-cli_linux_arm64.tar.gz)
desktop_darwin_arm64=$(sum notekpr-desktop_darwin_arm64.dmg)

fill() {
  sed -e "s/@VERSION@/$version/g" \
    -e "s/@SHA_CLI_DARWIN_ARM64@/$cli_darwin_arm64/" \
    -e "s/@SHA_CLI_LINUX_AMD64@/$cli_linux_amd64/" \
    -e "s/@SHA_CLI_LINUX_ARM64@/$cli_linux_arm64/" \
    -e "s/@SHA_DESKTOP_DARWIN_ARM64@/$desktop_darwin_arm64/" "$1" > "$2"
  if grep -q '@[A-Z0-9_]*@' "$2"; then
    echo "generate.sh: $1 has a placeholder this doesn't fill" >&2
    return 1
  fi
}
mkdir -p "$out/Formula" "$out/Casks"
fill "$here/notekpr-cli.rb" "$out/Formula/notekpr-cli.rb"
fill "$here/notekpr-desktop.rb" "$out/Casks/notekpr-desktop.rb"
