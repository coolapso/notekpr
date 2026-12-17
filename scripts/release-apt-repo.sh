#!/bin/sh
# Publish the CLI's and the desktop app's .deb packages to the apt repository
# Debian and Ubuntu install them and get their updates from (task
# release:apt:repo, which passes the settings below in the environment;
# docs/development.md, "The apt repository"). It takes the release's .deb
# files, adds them to the repository as it is in the bucket, writes what apt
# reads again (scripts/apt-index.py), signs it and uploads what changed.
#
# The repository is static files in a bucket (Cloudflare R2, which speaks
# S3) behind a cache that follows each file's Cache-Control: what never
# changes (the packages, the indexes by their hash) is cached for a year,
# the rest (the signed Release, the files that add the repository) for five
# minutes. The files go up before the Release that names them, and what was
# pruned is deleted last, so nobody is told of a file that isn't there. Run
# again, it uploads only what is missing.
#
# Secrets, each from the environment if set, else from notekpr's Infisical
# project (scripts/notekpr-secret.sh: prod): the bucket's key
# (REPO_ACCESS_KEY, REPO_SECRET_KEY: /cloudflare/R2_ACCESS_KEY_ID,
# /cloudflare/R2_SECRET_ACCESS_KEY), its S3 endpoint (REPO_S3_ENDPOINT:
# /cloudflare/R2_ENDPOINT) and the repository's signing key (APT_GPG_KEY:
# /apt/GPG_KEY; task apt:key made it). The signing key is imported into a
# keyring in memory (XDG_RUNTIME_DIR), removed when this ends.
set -eu
cd "$(dirname "$0")/.."

debs=${APT_DEBS:?the folder with the .deb files to publish, from the Taskfile}
repo=${APT_REPO_DIR:?where the repository is kept here, from the Taskfile}
url=${APT_REPO_URL:?the address the repository is served at, from the Taskfile}
bucket=${APT_BUCKET:?the bucket, from the Taskfile}
region=${REPO_S3_REGION:?the region of the bucket, from the Taskfile}
public_key=${APT_PUBLIC_KEY:?the public half of the signing key, from the Taskfile}
# The version the packages must be (the release's); none: any.
version=${APT_VERSION:-}
# How many versions before the newest stay: someone whose copy of the index
# is minutes old still finds its files, and an older version can be
# installed by its number.
keep=${APT_KEEP:-3}

for tool in python3 gpg aws; do
  command -v "$tool" >/dev/null || { echo "$tool is missing, which publishing the apt repository needs" >&2; exit 1; }
done
[ -f "$public_key" ] || { echo "No $public_key, the signing key's public half: task apt:key makes the key, once" >&2; exit 1; }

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
gpg_key=$(secret APT_GPG_KEY /apt/GPG_KEY)
# Only this bucket, with only this key (release-flatpak-repo.sh says why).
export AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY
export AWS_ENDPOINT_URL="$endpoint" AWS_DEFAULT_REGION="$region"
export AWS_CONFIG_FILE=/dev/null AWS_SHARED_CREDENTIALS_FILE=/dev/null
export AWS_REQUEST_CHECKSUM_CALCULATION=when_required AWS_RESPONSE_CHECKSUM_VALIDATION=when_required
export AWS_PAGER=

tmp=$(mktemp -d "${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/notekpr-apt.XXXXXX")
cleanup() {
  gpgconf --homedir "$tmp/gnupg" --kill all >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT
# Ctrl+C too: dash, unlike task's own shell, would leave the key behind.
trap 'exit 130' INT TERM HUP

# The signing key, and that it is the one people's installs trust.
mkdir -m 700 "$tmp/gnupg"
printf '%s\n' "$gpg_key" | gpg --homedir "$tmp/gnupg" --batch --quiet --import
fingerprint() { awk -F: '$1 == "fpr" { print $10; exit }'; }
key=$(gpg --homedir "$tmp/gnupg" --batch --list-secret-keys --with-colons | fingerprint)
published=$(gpg --batch --show-keys --with-colons "$public_key" | fingerprint)
if [ -z "$key" ] || [ "$key" != "$published" ]; then
  echo "The signing key (/apt/GPG_KEY) isn't the one $public_key is the public half of: apt would refuse what it signs" >&2
  exit 1
fi

# The repository as it is published: the bucket is what counts, the copy
# here only saves downloading it all again. An empty bucket: a new one.
s3=s3://$bucket
mkdir -p "$repo"
aws s3 sync "$s3" "$repo" --delete --only-show-errors \
  --exclude "*" --include "pool/*" --include "dists/*"

# The packages into it, and what apt reads written again. Release changes
# only when something it names did: then it is signed again, both ways apt
# looks for (InRelease, signed in place; Release.gpg beside Release).
dist=$repo/dists/stable
before=$(cat "$dist/Release" 2>/dev/null || true)
python3 scripts/apt-index.py "$repo" "$debs" --keep "$keep" ${version:+--version "$version"}
if [ "$before" != "$(cat "$dist/Release")" ] || [ ! -f "$dist/InRelease" ] || [ ! -f "$dist/Release.gpg" ]; then
  sign() { gpg --homedir "$tmp/gnupg" --batch --yes --local-user "$key" --digest-algo SHA512 "$@"; }
  sign --clearsign --output "$dist/InRelease" "$dist/Release"
  sign --armor --detach-sign --output "$dist/Release.gpg" "$dist/Release"
fi

# The files that add the repository: its key, and where it is.
mkdir "$tmp/site"
cp "$public_key" "$tmp/site/notekpr.gpg"
cat > "$tmp/site/notekpr.sources" <<EOF
Types: deb
URIs: $url
Suites: stable
Components: main
Signed-By: /etc/apt/keyrings/notekpr.gpg
EOF

year="public, max-age=31536000, immutable"
minutes="public, max-age=300"
# 1. What never changes: a package's name has its version, an index by hash
#    is named after its contents, so a file that is there is the right one.
aws s3 sync "$repo/pool" "$s3/pool" --size-only --cache-control "$year" --only-show-errors
aws s3 sync "$repo/dists" "$s3/dists" --size-only --cache-control "$year" --only-show-errors \
  --exclude "*" --include "*/by-hash/*"
# 2. What names those files, the signed Release last.
aws s3 sync "$repo/dists" "$s3/dists" --cache-control "$minutes" --only-show-errors \
  --exclude "*/by-hash/*" --exclude "stable/Release" --exclude "stable/Release.gpg" --exclude "stable/InRelease"
for file in Release Release.gpg InRelease; do
  aws s3 cp "$dist/$file" "$s3/dists/stable/$file" \
    --content-type text/plain --cache-control "$minutes" --only-show-errors
done
aws s3 cp "$tmp/site/notekpr.gpg" "$s3/notekpr.gpg" \
  --content-type application/pgp-keys --cache-control "$minutes" --only-show-errors
aws s3 cp "$tmp/site/notekpr.sources" "$s3/notekpr.sources" \
  --content-type text/plain --cache-control "$minutes" --only-show-errors
# The front page, for someone who opens the address in a browser.
REPO_ACCESS_KEY=$AWS_ACCESS_KEY_ID REPO_SECRET_KEY=$AWS_SECRET_ACCESS_KEY REPO_S3_ENDPOINT=$endpoint \
  REPO_PAGE=packaging/apt/index.html REPO_BUCKET=$bucket REPO_S3_REGION=$region REPO_PUBLIC_KEY=$public_key \
  scripts/repo-page.sh
# 3. What was pruned, now that nothing names it.
aws s3 sync "$repo/pool" "$s3/pool" --size-only --delete --cache-control "$year" --only-show-errors

echo "The apt repository at $url has:"
(cd "$repo" && find pool -name '*.deb' | sort | sed 's/^/  /')
