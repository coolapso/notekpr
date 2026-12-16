#!/bin/sh
# Upload the Flatpak repository's front page (packaging/flatpak/index.html),
# the signing key's fingerprint filled in from its committed public half.
# Each release does it (scripts/release-flatpak-repo.sh); task flatpak:page
# does it alone, for a change to the page between releases.
#
# The bucket's key comes from the environment if set (FLATPAK_ACCESS_KEY,
# FLATPAK_SECRET_KEY), else from notekpr's Infisical project
# (scripts/flatpak-secret.sh).
set -eu
cd "$(dirname "$0")/.."

bucket=${FLATPAK_BUCKET:?the bucket, from the Taskfile}
endpoint=${FLATPAK_S3_ENDPOINT:?the S3 endpoint of the bucket, from the Taskfile}
region=${FLATPAK_S3_REGION:?the region of the bucket, from the Taskfile}
public_key=${FLATPAK_PUBLIC_KEY:?the public half of the signing key, from the Taskfile}

for tool in gpg aws; do
  command -v "$tool" >/dev/null || { echo "$tool is missing, which uploading the page needs" >&2; exit 1; }
done
[ -f "$public_key" ] || { echo "No $public_key, the signing key's public half: task flatpak:key makes the key, once" >&2; exit 1; }

secret() {
  # $1: the variable, $2: its name in Infisical.
  eval "value=\${$1:-}"
  # shellcheck disable=SC2154 # set by eval
  [ -n "$value" ] || value=$(scripts/flatpak-secret.sh "$2")
  # Infisical gives nothing, without an error, for a secret that isn't there.
  [ -n "$value" ] || { echo "No /flatpak/$2 in Infisical (or $1 in the environment)" >&2; return 1; }
  printf '%s' "$value"
}
AWS_ACCESS_KEY_ID=$(secret FLATPAK_ACCESS_KEY SCALEWAY_ACCESS_KEY)
AWS_SECRET_ACCESS_KEY=$(secret FLATPAK_SECRET_KEY SCALEWAY_SECRET_KEY)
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

sed "s/@FINGERPRINT@/$key/" packaging/flatpak/index.html |
  aws s3 cp - "s3://$bucket/index.html" \
    --content-type "text/html; charset=utf-8" --cache-control "public, max-age=300" --only-show-errors
