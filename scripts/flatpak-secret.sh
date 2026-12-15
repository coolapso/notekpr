#!/bin/sh
# One of the Flatpak repository's secrets from Infisical, printed for a
# command substitution: key=$(scripts/flatpak-secret.sh GPG_KEY). They are
# notekpr's own, so they live in notekpr's Infisical project (the Taskfile's
# NOTEKPR_INFISICAL_PROJECT_ID, which the tasks that call this pass in their
# environment), environment `prod`, folder `/flatpak`: not with the release's
# shared ones (scripts/ci-secret.sh).
#
# --no-ask never asks anything (scripts/release-logins.sh), as
# scripts/ci-secret.sh's does.
set -eu
project=${NOTEKPR_INFISICAL_PROJECT_ID:?the Infisical project, from the Taskfile}
usage="usage: scripts/flatpak-secret.sh [--no-ask] NAME"

if [ "${1:-}" = --no-ask ]; then
  name=${2:?$usage}
  exec env -u DISPLAY -u WAYLAND_DISPLAY timeout 30 infisical secrets get --plain --silent \
    --domain="https://eu.infisical.com" --projectId "$project" --env prod --path /flatpak "$name" \
    </dev/null 2>/dev/null
fi
name=${1:?$usage}
exec infisical secrets get --plain \
  --domain="https://eu.infisical.com" \
  --projectId "$project" \
  --env prod --path /flatpak "$name"
