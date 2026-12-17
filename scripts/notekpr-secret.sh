#!/bin/sh
# One of notekpr's own secrets from Infisical, printed for a command
# substitution: key=$(scripts/notekpr-secret.sh /flatpak/GPG_KEY). They live
# in notekpr's Infisical project (the Taskfile's NOTEKPR_INFISICAL_PROJECT_ID,
# which the tasks that call this pass in their environment), environment
# `prod`, each in its folder (/flatpak: the Flatpak repository's signing key;
# /cloudflare: the key of the bucket it is served from): not with the
# release's shared ones (scripts/ci-secret.sh).
#
# --no-ask never asks anything (scripts/release-logins.sh), as
# scripts/ci-secret.sh's does.
set -eu
project=${NOTEKPR_INFISICAL_PROJECT_ID:?the Infisical project, from the Taskfile}
usage="usage: scripts/notekpr-secret.sh [--no-ask] /FOLDER/NAME"

ask=1
if [ "${1:-}" = --no-ask ]; then
  ask=
  shift
fi
secret=${1:?$usage}
folder=${secret%/*}
name=${secret##*/}
case $secret in /*/*) ;; *) echo "$usage" >&2; exit 2 ;; esac

if [ -z "$ask" ]; then
  exec env -u DISPLAY -u WAYLAND_DISPLAY timeout 30 infisical secrets get --plain --silent \
    --domain="https://eu.infisical.com" --projectId "$project" --env prod --path "$folder" "$name" \
    </dev/null 2>/dev/null
fi
exec infisical secrets get --plain \
  --domain="https://eu.infisical.com" \
  --projectId "$project" \
  --env prod --path "$folder" "$name"
