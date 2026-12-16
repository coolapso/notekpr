#!/bin/sh
# Publish a release's Homebrew formula (the CLI) and cask (the desktop app)
# to the tap, https://github.com/coolapso/homebrew-tap (task
# release:homebrew, once the release holds the CLI's and the macOS files):
#
#   scripts/release-homebrew.sh          for the release tagged at HEAD
#   scripts/release-homebrew.sh v1.2.3   for that release
#
# packaging/homebrew/generate.sh makes them from the checksum lists on the
# GitHub Release, and they go to the tap as one commit. Run again for the
# same release, nothing changes and nothing is pushed.
#
# The token that may push to the tap: HOMEBREW_TAP_TOKEN in the environment,
# else the `homebrew_tap` secret from Infisical (scripts/ci-secret.sh). Git
# is given it for this push only: no credential helper of yours sees it.
set -eu
cd "$(dirname "$0")/.."

repo=coolapso/notekpr
tap=https://github.com/coolapso/homebrew-tap.git

tag=${1:-}
if [ -z "$tag" ]; then
  tag=$(git describe --exact-match --tags --match 'v[0-9]*' HEAD 2> /dev/null) || {
    echo "HEAD has no release tag: name the release (scripts/release-homebrew.sh v1.2.3)" >&2
    exit 1
  }
fi
version=${tag#v}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

gh release download "$tag" --repo "$repo" --dir "$work/sums" \
  --pattern notekpr_checksums.txt --pattern notekpr_macos_checksums.txt
for list in notekpr_checksums.txt notekpr_macos_checksums.txt; do
  [ -f "$work/sums/$list" ] || {
    echo "$tag has no $list yet: task release:clients adds the CLI's files, task release:macos:dispatch the macOS ones" >&2
    exit 1
  }
done
packaging/homebrew/generate.sh "$version" "$work/sums" "$work/new"

git clone --quiet --depth 1 "$tap" "$work/tap"
mkdir -p "$work/tap/Formula" "$work/tap/Casks"
cp "$work/new/Formula/notekpr-cli.rb" "$work/tap/Formula/"
cp "$work/new/Casks/notekpr-desktop.rb" "$work/tap/Casks/"
git -C "$work/tap" add Formula/notekpr-cli.rb Casks/notekpr-desktop.rb
if git -C "$work/tap" diff --cached --quiet; then
  echo "The tap already has notekpr $version"
  exit 0
fi
git -C "$work/tap" commit --quiet -m "notekpr-cli, notekpr-desktop $version"

token=${HOMEBREW_TAP_TOKEN:-}
[ -n "$token" ] || token=$(scripts/ci-secret.sh homebrew_tap)
# Infisical gives nothing, without an error, for a secret that isn't there.
[ -n "$token" ] || {
  echo "No homebrew_tap secret in Infisical (or HOMEBREW_TAP_TOKEN in the environment)" >&2
  exit 1
}
# The first, empty helper leaves out the ones git is configured with, which
# could otherwise keep the token.
# shellcheck disable=SC2016 # the helper's own shell reads the variable
HOMEBREW_TAP_TOKEN=$token GIT_TERMINAL_PROMPT=0 git -C "$work/tap" \
  -c credential.helper= \
  -c 'credential.helper=!f() { echo username=x-access-token; echo "password=$HOMEBREW_TAP_TOKEN"; }; f' \
  push --quiet origin HEAD
echo "The tap has notekpr $version: brew install coolapso/tap/notekpr-cli, brew install --cask coolapso/tap/notekpr-desktop"
