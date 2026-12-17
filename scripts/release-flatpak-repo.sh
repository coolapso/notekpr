#!/bin/sh
# Publish the desktop app's Flatpak to the Flatpak repository people install
# it and get its updates from (task release:flatpak:repo, which passes the
# settings below in the environment; docs/development.md, "The Flatpak
# repository"). It takes the builds release:flatpak made, one for each
# architecture, adds them, signed, to the repository as it is in the bucket,
# and uploads what changed.
#
# The repository is static files in a bucket (Cloudflare R2, which speaks
# S3) behind a cache that follows each file's Cache-Control: what never changes (objects, deltas) is cached
# for a year, the rest (summary, refs, the files that add the repository)
# for five minutes. The files go up before the summary that names them, and
# what was pruned is deleted last, so nobody is told of a file that isn't
# there. Run again, it uploads only what is missing.
#
# Secrets, each from the environment if set, else from notekpr's Infisical
# project (scripts/notekpr-secret.sh: prod): the bucket's key
# (REPO_ACCESS_KEY, REPO_SECRET_KEY: /cloudflare/R2_ACCESS_KEY_ID,
# /cloudflare/R2_SECRET_ACCESS_KEY), its S3 endpoint (REPO_S3_ENDPOINT:
# /cloudflare/R2_ENDPOINT) and the repository's signing key
# (FLATPAK_GPG_KEY: /flatpak/GPG_KEY; task flatpak:key made it). The signing key is imported into a keyring in memory
# (XDG_RUNTIME_DIR), removed when this ends.
set -eu
cd "$(dirname "$0")/.."

app=${FLATPAK_APP:?the app, from the Taskfile}
branch=${FLATPAK_BRANCH:?the branch apps are installed from, from the Taskfile}
build=${FLATPAK_BUILD_REPO:?the build to publish, from the Taskfile}
repo=${FLATPAK_REPO_DIR:?where the repository is kept here, from the Taskfile}
url=${FLATPAK_REPO_URL:?the address the repository is served at, from the Taskfile}
bucket=${FLATPAK_BUCKET:?the bucket, from the Taskfile}
region=${REPO_S3_REGION:?the region of the bucket, from the Taskfile}
public_key=${FLATPAK_PUBLIC_KEY:?the public half of the signing key, from the Taskfile}
# How many versions before the newest stay: someone whose copy of the
# summary is minutes old, or who updates from an older version, still finds
# its files.
keep=${FLATPAK_KEEP:-3}
# The architectures the build has the app for.
arches=${FLATPAK_ARCHES:-x86_64 aarch64}

for tool in flatpak ostree gpg aws; do
  command -v "$tool" >/dev/null || { echo "$tool is missing, which publishing the Flatpak needs" >&2; exit 1; }
done
for arch in $arches; do
  ostree --repo="$build" rev-parse "app/$app/$arch/$branch" >/dev/null 2>&1 || {
    echo "No build of app/$app/$arch/$branch in $build: task release:flatpak makes it" >&2
    exit 1
  }
done
[ -f "$public_key" ] || { echo "No $public_key, the signing key's public half: task flatpak:key makes the key, once" >&2; exit 1; }

secret() {
  # $1: the variable, $2: its name in Infisical.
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
gpg_key=$(secret FLATPAK_GPG_KEY /flatpak/GPG_KEY)
# Only this bucket, with only this key: nothing of your own AWS settings.
# The checksum settings: S3 servers other than Amazon's refuse the ones the
# AWS CLI otherwise adds.
export AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY
export AWS_ENDPOINT_URL="$endpoint" AWS_DEFAULT_REGION="$region"
export AWS_CONFIG_FILE=/dev/null AWS_SHARED_CREDENTIALS_FILE=/dev/null
export AWS_REQUEST_CHECKSUM_CALCULATION=when_required AWS_RESPONSE_CHECKSUM_VALIDATION=when_required
export AWS_PAGER=

tmp=$(mktemp -d "${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/notekpr-flatpak.XXXXXX")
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
  echo "The signing key (/flatpak/GPG_KEY) isn't the one $public_key is the public half of: installs would refuse what it signs" >&2
  exit 1
fi

# The repository as it is published: the bucket is what counts, the copy
# here only saves downloading it all again. An empty bucket: a new one.
s3=s3://$bucket/repo
mkdir -p "$repo"
aws s3 sync "$s3" "$repo" --delete --only-show-errors
# Folders ostree expects, which a bucket doesn't keep when they are empty.
if [ -f "$repo/config" ]; then
  mkdir -p "$repo/tmp" "$repo/state" "$repo/extensions" "$repo/refs/heads" "$repo/refs/remotes" "$repo/refs/mirrors"
else
  ostree init --mode=archive-z2 --repo="$repo"
fi

# The builds, signed, on top of what is there (nothing new if they already
# are), then the repository's own files: the store page software centres show
# (AppStream), deltas from older versions, the summary; older versions go.
for arch in $arches; do
  ref=app/$app/$arch/$branch
  flatpak build-commit-from --no-update-summary --gpg-sign="$key" --gpg-homedir="$tmp/gnupg" \
    --src-repo="$build" --src-ref="$ref" "$repo" "$ref"
done
flatpak build-update-repo --gpg-sign="$key" --gpg-homedir="$tmp/gnupg" \
  --title="notekpr" --comment="notekpr's desktop app" --homepage="https://notekpr.md" \
  --default-branch="$branch" --generate-static-deltas --prune --prune-depth="$keep" "$repo"

# The files that add the repository, and install the app from it (which
# names Flathub for GNOME's runtime).
gpg_base64=$(base64 -w0 "$public_key")
mkdir "$tmp/site"
cat > "$tmp/site/notekpr.flatpakrepo" <<EOF
[Flatpak Repo]
Title=notekpr
Comment=notekpr's desktop app
Description=notekpr's desktop app, from the people who make it: end-to-end encrypted, local-first Markdown notes.
Homepage=https://notekpr.md
Url=$url/repo/
DefaultBranch=$branch
GPGKey=$gpg_base64
EOF
cat > "$tmp/site/$app.flatpakref" <<EOF
[Flatpak Ref]
Name=$app
Branch=$branch
Title=notekpr
Homepage=https://notekpr.md
Url=$url/repo/
SuggestRemoteName=notekpr
RuntimeRepo=https://dl.flathub.org/repo/flathub.flatpakrepo
IsRuntime=false
GPGKey=$gpg_base64
EOF

year="public, max-age=31536000, immutable"
minutes="public, max-age=300"
# What ostree keeps for itself stays here.
own="--exclude tmp/* --exclude state/* --exclude .lock"
# 1. What never changes: named after its contents, so a file that is there
#    is the right one.
for dir in objects deltas; do
  [ -d "$repo/$dir" ] || continue
  aws s3 sync "$repo/$dir" "$s3/$dir" --size-only --cache-control "$year" --only-show-errors
done
# 2. What names those files, the summary last.
# shellcheck disable=SC2086 # one argument per word
aws s3 sync "$repo" "$s3" $own --exclude "objects/*" --exclude "deltas/*" --exclude "summary*" \
  --cache-control "$minutes" --only-show-errors
for file in summary.idx summary.idx.sig summary summary.sig; do
  [ -f "$repo/$file" ] || continue
  aws s3 cp "$repo/$file" "$s3/$file" --cache-control "$minutes" --only-show-errors
done
aws s3 cp "$tmp/site/notekpr.flatpakrepo" "s3://$bucket/notekpr.flatpakrepo" \
  --content-type application/vnd.flatpak.repo --cache-control "$minutes" --only-show-errors
aws s3 cp "$tmp/site/$app.flatpakref" "s3://$bucket/$app.flatpakref" \
  --content-type application/vnd.flatpak.ref --cache-control "$minutes" --only-show-errors
# The front page, for someone who opens the address in a browser.
REPO_ACCESS_KEY=$AWS_ACCESS_KEY_ID REPO_SECRET_KEY=$AWS_SECRET_ACCESS_KEY REPO_S3_ENDPOINT=$endpoint \
  REPO_PAGE=packaging/flatpak/index.html REPO_BUCKET=$bucket REPO_S3_REGION=$region REPO_PUBLIC_KEY=$public_key \
  scripts/repo-page.sh
# 3. What was pruned, now that nothing names it.
# shellcheck disable=SC2086 # one argument per word
aws s3 sync "$repo" "$s3" $own --size-only --delete --cache-control "$minutes" --only-show-errors

for arch in $arches; do
  ref=app/$app/$arch/$branch
  echo "The Flatpak repository at $url has $ref at $(ostree --repo="$repo" rev-parse "$ref")"
done
