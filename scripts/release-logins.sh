#!/bin/sh
# Every login a release needs, checked before anything starts (task release,
# task release:publish): a sign-in that has expired stops the release here,
# saying what to do, instead of halfway through publishing it. Each check
# does what its step will, without asking anything: no terminal, no browser.
# Where a step takes a secret from the environment or, in CI, from Infisical,
# so does its check (AUR_KEY, COPR_CONFIG, GHCR_PASSWORD).
set -u
project=${CI_INFISICAL_PROJECT_ID:?the Infisical project, from the Taskfile}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
bad=
ok() { printf '✓ %s\n' "$1"; }
no() { printf '✗ %s\n' "$1" >&2; bad=1; }

# A secret from Infisical, as the release takes it, never asking: an expired
# sign-in would otherwise wait for one in a browser.
secret() {
  env -u DISPLAY -u WAYLAND_DISPLAY timeout 30 infisical secrets get --plain --silent \
    --domain="https://eu.infisical.com" --projectId "$project" --env ci "$1" \
    </dev/null 2>/dev/null
}

# GitHub: semrel, GoReleaser, the macOS build and the COPR builds' source.
if [ -n "${GITHUB_TOKEN:-}${GH_TOKEN:-}" ] || gh auth status >/dev/null 2>&1; then
  ok "GitHub"
else
  no "GitHub: gh auth login (or GITHUB_TOKEN in the environment)"
fi

# The images' registry (docker:login): its password from Infisical, tried on
# a configuration of its own (yours stays as it is).
password=${GHCR_PASSWORD:-}
[ -n "$password" ] || password=$(secret ghcr) || password=
if [ -z "$password" ]; then
  no "Infisical, where the images' registry password is: infisical login --domain https://eu.infisical.com (or GHCR_PASSWORD in the environment)"
elif err=$(printf '%s' "$password" | DOCKER_CONFIG="$tmp/docker" \
  docker login ghcr.io -u coolapso --password-stdin 2>&1 >/dev/null); then
  ok "GHCR (the images)"
else
  no "GHCR (the images) refused the password, the ghcr secret in Infisical (a GitHub token that writes packages): $(printf '%s' "$err" | tail -1)"
fi

# The AUR (release:clients): the SSH key GoReleaser will use, found as it
# finds it there, without ssh's agent: GoReleaser can't ask for a passphrase.
key=
if [ -n "${AUR_KEY:-}" ]; then
  key=$tmp/aur
elif [ -n "${CI:-}" ]; then
  AUR_KEY=$(secret aur) && key=$tmp/aur
else
  key=${AUR_KEY_FILE:-}
  if [ -z "$key" ]; then
    for f in $(ssh -G aur.archlinux.org 2>/dev/null | awk '$1 == "identityfile" { print $2 }'); do
      # shellcheck disable=SC2088 # ssh -G writes a literal ~/
      case $f in "~/"*) f=$HOME/${f#"~/"} ;; esac
      if [ -f "$f" ]; then key=$f; break; fi
    done
  fi
fi
if [ "$key" = "$tmp/aur" ]; then
  (umask 077 && printf '%s\n' "$AUR_KEY" > "$key")
fi
if [ -z "$key" ]; then
  no "AUR: no SSH key for it: set AUR_KEY_FILE"
elif [ ! -r "$key" ]; then
  no "AUR: no SSH key at $key"
elif ssh -F /dev/null -i "$key" -o IdentitiesOnly=yes -o IdentityAgent=none -o BatchMode=yes \
  -o StrictHostKeyChecking=accept-new aur@aur.archlinux.org help </dev/null >/dev/null 2>&1; then
  ok "AUR"
else
  no "AUR refused the SSH key $key (or it has a passphrase, which GoReleaser can't give)"
fi

# COPR (release:copr): its API token lasts 180 days. copr-cli has no command
# that checks it (whoami reads the name from the file), so COPR's API is
# asked, as copr's own client does it; the token goes to curl on stdin.
copr_takes() {
  login=$(sed -nE 's/^login *= *//p' "$1")
  token=$(sed -nE 's/^token *= *//p' "$1")
  url=$(sed -nE 's/^copr_url *= *//p' "$1")
  printf 'user = "%s:%s"\n' "$login" "$token" |
    curl -sf -K - -o /dev/null --max-time 30 "${url:-https://copr.fedorainfracloud.org}/api_3/auth-check"
}
config=$HOME/.config/copr
if [ -n "${COPR_CONFIG:-}" ]; then
  config=$tmp/copr
  printf '%s\n' "$COPR_CONFIG" > "$config"
elif [ -n "${CI:-}" ]; then
  config=$tmp/copr
  secret copr > "$config" || rm -f "$config"
fi
if ! command -v copr-cli >/dev/null; then
  no "COPR: copr-cli is missing (Arch: sudo pacman -S copr-cli; or task tools:copr)"
elif [ ! -f "$config" ]; then
  no "COPR: no configuration for copr-cli: save the one https://copr.fedorainfracloud.org/api/ gives you as ~/.config/copr"
elif copr_takes "$config"; then
  ok "COPR"
else
  no "COPR refused copr-cli's token (it lasts 180 days): save a new configuration from https://copr.fedorainfracloud.org/api/ as ~/.config/copr"
fi

# Cloudflare (docs:deploy).
if ! command -v wrangler >/dev/null; then
  no "Cloudflare: wrangler is missing, which publishes the docs site (Arch: wrangler)"
elif [ -n "${CLOUDFLARE_API_TOKEN:-}" ] || wrangler whoami </dev/null 2>/dev/null | grep -q "You are logged in"; then
  ok "Cloudflare (the docs site)"
else
  no "Cloudflare: wrangler login (or CLOUDFLARE_API_TOKEN in the environment)"
fi

if [ -n "$bad" ]; then
  echo "Nothing was started: sign in where it says, then run it again." >&2
  exit 1
fi
