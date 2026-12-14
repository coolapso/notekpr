#!/bin/sh
# One secret from Infisical's `ci` environment, printed for a command
# substitution: AUR_KEY=$(scripts/ci-secret.sh aur). The project is the
# Taskfile's CI_INFISICAL_PROJECT_ID, which the tasks that call this pass in
# their environment.
#
# --no-ask never asks anything (scripts/release-logins.sh, which checks the
# sign-ins): no browser, nothing from the terminal, at most 30 seconds, and
# Infisical's own messages left out. Without it, an expired sign-in waits
# for one in a browser.
set -eu
project=${CI_INFISICAL_PROJECT_ID:?the Infisical project, from the Taskfile}
usage="usage: scripts/ci-secret.sh [--no-ask] NAME"

if [ "${1:-}" = --no-ask ]; then
  name=${2:?$usage}
  exec env -u DISPLAY -u WAYLAND_DISPLAY timeout 30 infisical secrets get --plain --silent \
    --domain="https://eu.infisical.com" --projectId "$project" --env ci "$name" \
    </dev/null 2>/dev/null
fi
name=${1:?$usage}
exec infisical secrets get --plain \
  --domain="https://eu.infisical.com" \
  --projectId "$project" \
  --env ci "$name"
