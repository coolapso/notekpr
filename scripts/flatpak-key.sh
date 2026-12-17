#!/bin/sh
# Make the Flatpak repository's signing key, once (task flatpak:key, which
# passes the settings in the environment). Every install of the app from the
# repository trusts this key for good: replacing it means everyone adding the
# repository again, so this refuses to make a second one.
#
# The private half goes to notekpr's Infisical project (prod,
# /flatpak/GPG_KEY, where scripts/release-flatpak-repo.sh reads it) and
# nowhere else: it is made in a
# keyring in memory (XDG_RUNTIME_DIR), removed when this ends. The public
# half is written to packaging/flatpak/notekpr.gpg, to commit. No passphrase
# (a release can't ask for one) and no expiry (an expired key stops updates).
set -eu
cd "$(dirname "$0")/.."

project=${NOTEKPR_INFISICAL_PROJECT_ID:?the Infisical project, from the Taskfile}
public_key=${FLATPAK_PUBLIC_KEY:?where the public half goes, from the Taskfile}
url=${FLATPAK_REPO_URL:?the address the repository is served at, from the Taskfile}

if [ -e "$public_key" ]; then
  echo "$public_key is there: the repository has its key. Installs trust that one; a new one would lock them out." >&2
  exit 1
fi
if [ -z "${XDG_RUNTIME_DIR:-}" ]; then
  echo "XDG_RUNTIME_DIR isn't set: the key is made there, in memory, never on disk" >&2
  exit 1
fi
# Before making a key: that Infisical has none yet (a secret that isn't
# there comes back empty, without an error).
if [ -n "$(scripts/notekpr-secret.sh --no-ask /flatpak/GPG_KEY 2>/dev/null)" ]; then
  echo "Infisical already has /flatpak/GPG_KEY, without its public half here: restore $public_key from it, or delete the secret first" >&2
  exit 1
fi

tmp=$(mktemp -d "$XDG_RUNTIME_DIR/notekpr-flatpak-key.XXXXXX")
cleanup() {
  gpgconf --homedir "$tmp/gnupg" --kill all >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

mkdir -m 700 "$tmp/gnupg"
gpg --homedir "$tmp/gnupg" --batch --quiet --passphrase "" \
  --quick-generate-key "notekpr Flatpak repository (${url#https://})" rsa4096 sign never
(umask 077 && gpg --homedir "$tmp/gnupg" --batch --armor --export-secret-keys > "$tmp/private.asc")
# The value from a file, in memory too: never an argument, never printed.
infisical secrets set "GPG_KEY=@$tmp/private.asc" --silent \
  --domain="https://eu.infisical.com" --projectId "$project" --env prod --path /flatpak >/dev/null
gpg --homedir "$tmp/gnupg" --batch --export > "$public_key"

echo "The signing key is in Infisical (notekpr, prod, /flatpak/GPG_KEY). Its public half is $public_key: commit it."
gpg --batch --show-keys "$public_key"
