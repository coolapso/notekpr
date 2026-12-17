#!/bin/sh
# Make the signing key of one of notekpr's package repositories, once (task
# flatpak:key, task apt:key, which pass the settings in the environment).
# Every install from the repository trusts this key for good: replacing it
# means everyone adding the repository again, so this refuses to make a
# second one.
#
# The private half goes to notekpr's Infisical project (prod, the folder and
# name REPO_KEY_SECRET gives, where the repository's publishing reads it;
# the folder must be there) and nowhere else: it is made in a keyring in
# memory (XDG_RUNTIME_DIR), removed when this ends. The public half is
# written to REPO_PUBLIC_KEY, to commit. No passphrase (a release can't ask
# for one) and no expiry (an expired key stops updates).
set -eu
cd "$(dirname "$0")/.."

project=${NOTEKPR_INFISICAL_PROJECT_ID:?the Infisical project, from the Taskfile}
name=${REPO_KEY_NAME:?whose key it is, from the Taskfile}
secret=${REPO_KEY_SECRET:?where the private half goes in Infisical (/folder/NAME), from the Taskfile}
public_key=${REPO_PUBLIC_KEY:?where the public half goes, from the Taskfile}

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
if [ -n "$(scripts/notekpr-secret.sh --no-ask "$secret" 2>/dev/null)" ]; then
  echo "Infisical already has $secret, without its public half here: restore $public_key from it, or delete the secret first" >&2
  exit 1
fi

tmp=$(mktemp -d "$XDG_RUNTIME_DIR/notekpr-repo-key.XXXXXX")
cleanup() {
  gpgconf --homedir "$tmp/gnupg" --kill all >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

mkdir -m 700 "$tmp/gnupg"
gpg --homedir "$tmp/gnupg" --batch --quiet --passphrase "" \
  --quick-generate-key "$name" rsa4096 sign never
(umask 077 && gpg --homedir "$tmp/gnupg" --batch --armor --export-secret-keys > "$tmp/private.asc")
# The value from a file, in memory too: never an argument, never printed.
infisical secrets set "${secret##*/}=@$tmp/private.asc" --silent \
  --domain="https://eu.infisical.com" --projectId "$project" --env prod --path "${secret%/*}" >/dev/null
# Infisical says nothing of a folder that isn't there: only reading it back tells.
if [ -z "$(scripts/notekpr-secret.sh --no-ask "$secret" 2>/dev/null)" ]; then
  echo "Infisical didn't keep $secret (is the folder ${secret%/*} there?): no key was made" >&2
  exit 1
fi
mkdir -p "$(dirname "$public_key")"
gpg --homedir "$tmp/gnupg" --batch --export > "$public_key"

echo "The signing key is in Infisical (notekpr, prod, $secret). Its public half is $public_key: commit it."
gpg --batch --show-keys "$public_key"
