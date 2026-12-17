#!/bin/sh
# Upload the front page of one of notekpr's package repositories (the
# Flatpak one: packaging/flatpak/index.html; apt's: packaging/apt/index.html),
# the signing key's fingerprint filled in from its committed public half.
# Each release does it (scripts/release-flatpak-repo.sh,
# scripts/release-apt-repo.sh); task flatpak:page and task apt:page do it
# alone, for a change to the page between releases.
#
# The bucket's key and S3 endpoint come from the environment if set
# (REPO_ACCESS_KEY, REPO_SECRET_KEY, REPO_S3_ENDPOINT), else from notekpr's
# Infisical project (scripts/notekpr-secret.sh).
set -eu
cd "$(dirname "$0")/.."

page=${REPO_PAGE:?the page, from the Taskfile}
bucket=${REPO_BUCKET:?the bucket, from the Taskfile}
region=${REPO_S3_REGION:?the region of the bucket, from the Taskfile}
public_key=${REPO_PUBLIC_KEY:?the public half of the signing key, from the Taskfile}

for tool in gpg aws; do
  command -v "$tool" >/dev/null || { echo "$tool is missing, which uploading the page needs" >&2; exit 1; }
done
[ -f "$public_key" ] || { echo "No $public_key, the signing key's public half: the repository's key task makes the key, once" >&2; exit 1; }

secret() {
  # $1: the variable, $2: its folder and name in Infisical.
  eval "value=\${$1:-}"
  # shellcheck disable=SC2154 # set by eval
  [ -n "$value" ] || value=$(scripts/notekpr-secret.sh "$2")
  # Infisical gives nothing, without an error, for a secret that isn't there.
  [ -n "$value" ] || { echo "No $2 in Infisical (or $1 in the environment)" >&2; return 1; }
  printf '%s' "$value"
}
AWS_ACCESS_KEY_ID=$(secret REPO_ACCESS_KEY /cloudflare/R2_ACCESS_KEY_ID)
AWS_SECRET_ACCESS_KEY=$(secret REPO_SECRET_KEY /cloudflare/R2_SECRET_ACCESS_KEY)
# The bucket's S3 endpoint, which names the account.
endpoint=$(secret REPO_S3_ENDPOINT /cloudflare/R2_ENDPOINT)
# Only this bucket, with only this key (release-flatpak-repo.sh says why).
export AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY
export AWS_ENDPOINT_URL="$endpoint" AWS_DEFAULT_REGION="$region"
export AWS_CONFIG_FILE=/dev/null AWS_SHARED_CREDENTIALS_FILE=/dev/null
export AWS_REQUEST_CHECKSUM_CALCULATION=when_required AWS_RESPONSE_CHECKSUM_VALIDATION=when_required
export AWS_PAGER=

# The fingerprint in groups of four.
key=$(gpg --batch --show-keys --with-colons "$public_key" | awk -F: '$1 == "fpr" { print $10; exit }')
[ -n "$key" ] || { echo "$public_key holds no key" >&2; exit 1; }
key=$(printf '%s' "$key" | sed 's/..../& /g; s/ $//')

sed "s/@FINGERPRINT@/$key/" "$page" |
  aws s3 cp - "s3://$bucket/index.html" \
    --content-type "text/html; charset=utf-8" --cache-control "public, max-age=300" --only-show-errors
