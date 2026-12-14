#!/bin/sh
# Have COPR build the CLI and the desktop app for the release tagged at HEAD
# (task release:copr, which passes the tag, its version and the COPR project
# in the environment), from the source archive on its GitHub Release, and
# wait for them. Run again, it waits for the builds it started before
# (dist/copr/<version>/builds) and starts again only those that failed.
#
# copr-cli's configuration (its API token): COPR_CONFIG's contents if
# set; in CI the `copr` secret from Infisical; elsewhere your own,
# ~/.config/copr. Builds get internet access: cargo fetches the
# crates Cargo.lock pins. Ctrl+C stops waiting, not the builds.
set -eu
cd "$(dirname "$0")/.."
tag=${RELEASE_TAG:?the release tag, from the Taskfile}
version=${RELEASE_VERSION:?the release version, from the Taskfile}
project=${COPR_PROJECT:?the COPR project, from the Taskfile}

if [ -z "${COPR_CONFIG:-}" ] && [ -n "${CI:-}" ]; then
  COPR_CONFIG=$(infisical secrets get --plain \
    --domain="https://eu.infisical.com" \
    --projectId "${CI_INFISICAL_PROJECT_ID:?the Infisical project, from the Taskfile}" \
    --env ci copr)
fi
config=$HOME/.config/copr
if [ -n "${COPR_CONFIG:-}" ]; then
  config=$(mktemp)
  trap 'rm -f "$config"' EXIT
  # Ctrl+C too: dash, unlike task's own shell, would leave it behind.
  trap 'exit 130' INT TERM HUP
  printf '%s\n' "$COPR_CONFIG" > "$config"
elif [ ! -f "$config" ]; then
  echo "No configuration for copr-cli: save the one https://copr.fedorainfracloud.org/api/ gives you as ~/.config/copr" >&2
  exit 1
fi
# The source RPMs, from the source archive on the release: COPR
# builds what was published, whatever dist/clients holds.
dir=dist/copr/$version
mkdir -p "$dir"
gh release download "$tag" --repo coolapso/notekpr --pattern "notekpr-$version.tar.gz" --dir "$dir" --clobber
packaging/run.sh packaging/rpm/srpm.sh "$dir"
# One build per package, kept in $dir/builds ("<package> <build>")
# as soon as COPR takes it: run again, this waits for those, and
# starts one again only where there is none or it failed.
ids=
for srpm in "$dir"/*.src.rpm; do
  name=${srpm##*/}
  name=${name%-*-*}
  id=$(awk -v name="$name" '$1 == name { id = $2 } END { print id }' "$dir/builds" 2>/dev/null || true)
  if [ -n "$id" ]; then
    state=$(copr-cli --config "$config" status "$id")
    echo "$name: build $id, $state"
    case $state in failed|canceled) id= ;; esac
  fi
  if [ -z "$id" ]; then
    out=$(copr-cli --config "$config" build --nowait --enable-net on "$project" "$srpm") || exit 1
    printf '%s\n' "$out"
    id=$(printf '%s\n' "$out" | sed -n 's/^Created builds: //p')
    if [ -z "$id" ]; then
      echo "COPR gave no build number for $srpm" >&2
      exit 1
    fi
    echo "$name $id" >> "$dir/builds"
  fi
  ids="$ids $id"
done
# shellcheck disable=SC2086 # one argument per build
copr-cli --config "$config" watch-build $ids
