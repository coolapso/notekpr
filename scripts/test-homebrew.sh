#!/bin/sh
# The Homebrew formula and cask (packaging/homebrew), made for a release
# that is out and checked in Homebrew's own image, in Docker (task
# test:homebrew): Homebrew's style and audit checks for both, then the CLI
# installed from the formula as `brew install` does, its test run and its
# completions looked for. Nothing is published.
#
#   scripts/test-homebrew.sh          for the newest release
#   scripts/test-homebrew.sh 1.2.3    for that one
#
# The cask itself installs on macOS only: try it there
# (docs/development.md, "Homebrew").
set -eu
cd "$(dirname "$0")/.."

repo=coolapso/notekpr
version=${1:-}
if [ -z "$version" ]; then
  version=$(gh release view --repo "$repo" --json tagName --jq .tagName)
  version=${version#v}
fi

out=target-release/homebrew
rm -rf "$out"
mkdir -p "$out"
gh release download "v$version" --repo "$repo" --dir "$out/sums" \
  --pattern notekpr_checksums.txt --pattern notekpr_macos_checksums.txt
packaging/homebrew/generate.sh "$version" "$out/sums" "$out/tap"

# The tap as a folder where Homebrew keeps taps, so everything below is as
# for anyone who has tapped it.
# shellcheck disable=SC2016 # the container's shell reads these
docker run --rm -v "$PWD/$out/tap:/tap:ro" -e NOTEKPR_VERSION="$version" \
  -e HOMEBREW_NO_AUTO_UPDATE=1 -e HOMEBREW_NO_ANALYTICS=1 -e HOMEBREW_NO_ENV_HINTS=1 \
  homebrew/brew:latest sh -c '
    set -eu
    tap=$(brew --repository)/Library/Taps/coolapso/homebrew-tap
    mkdir -p "$tap"
    cp -r /tap/Formula /tap/Casks "$tap/"
    brew style coolapso/tap
    brew audit --strict --formula coolapso/tap/notekpr-cli
    brew audit --cask coolapso/tap/notekpr-desktop
    brew install coolapso/tap/notekpr-cli
    brew test coolapso/tap/notekpr-cli
    test "$(notekpr --version)" = "notekpr $NOTEKPR_VERSION"
    prefix=$(brew --prefix)
    test -e "$prefix/etc/bash_completion.d/notekpr"
    test -e "$prefix/share/zsh/site-functions/_notekpr"
    test -e "$prefix/share/fish/vendor_completions.d/notekpr.fish"
  '
echo "test:homebrew: the formula and the cask of $version pass, and the CLI installs from the formula"
