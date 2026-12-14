#!/bin/sh
# Publish the CLI and the desktop app for the release tagged at HEAD with
# GoReleaser (task release:clients, once the Flatpak file is made): their
# files and packages on the GitHub Release, and the AUR packages.
#
# The AUR's SSH key, its contents in AUR_KEY: in CI the `aur` secret
# from Infisical; elsewhere the key your ssh uses for the AUR (the first
# of `ssh -G aur.archlinux.org`'s identity files there is), or the file
# AUR_KEY_FILE names. It must have no passphrase: GoReleaser can't ask.
set -eu
cd "$(dirname "$0")/.."

GITHUB_TOKEN="${GITHUB_TOKEN:-$(gh auth token)}"
export GITHUB_TOKEN
if [ -z "${AUR_KEY:-}" ]; then
  if [ -n "${CI:-}" ]; then
    AUR_KEY=$(infisical secrets get --plain \
      --domain="https://eu.infisical.com" \
      --projectId "${CI_INFISICAL_PROJECT_ID:?the Infisical project, from the Taskfile}" \
      --env ci aur)
  else
    key=${AUR_KEY_FILE:-}
    if [ -z "$key" ]; then
      for f in $(ssh -G aur.archlinux.org 2>/dev/null | awk '$1 == "identityfile" { print $2 }'); do
        # shellcheck disable=SC2088 # ssh -G writes a literal ~/
        case $f in "~/"*) f=$HOME/${f#"~/"} ;; esac
        if [ -f "$f" ]; then key=$f; break; fi
      done
    fi
    if [ -z "$key" ]; then
      echo "No SSH key for the AUR: set AUR_KEY_FILE" >&2
      exit 1
    fi
    AUR_KEY=$(cat "$key")
  fi
  export AUR_KEY
fi
packaging/run.sh goreleaser release --clean
