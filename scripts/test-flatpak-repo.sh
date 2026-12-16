#!/usr/bin/env bash
# Publishing to the Flatpak repository (scripts/release-flatpak-repo.sh), end
# to end, against a local Garage, an S3-compatible server, in Docker: a small
# stand-in app is published, installed from the repository as anyone would,
# published again changed, and updated. Nothing of yours is touched: the app
# is installed into a Flatpak folder of the test's own, the signing key is
# made for the test, and everything is removed afterwards.
#
# Needs GNOME's SDK for your user (task flatpak:deps): its version in
# FLATPAK_GNOME, which task test:flatpak:repo passes.
set -euo pipefail
cd "$(dirname "$0")/.."

IMAGE=dxflrs/garage:v2.1.0
NAME="notekpr-test-flatpak-$$"
# Garage's web server answers for the bucket named as the host asked for.
BUCKET=localhost
APP=md.notekpr.Notekpr
gnome=${FLATPAK_GNOME:?the GNOME runtime version, from the Taskfile}

hex() { od -An -tx1 -N"$1" /dev/urandom | tr -d ' \n'; }

dir=$(mktemp -d)
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  gpgconf --homedir "$dir/gnupg" --kill all >/dev/null 2>&1 || true
  rm -rf "$dir"
}
trap cleanup EXIT

cat >"$dir/garage.toml" <<'EOF'
metadata_dir = "/var/lib/garage/meta"
data_dir = "/var/lib/garage/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "[::]:3901"
rpc_public_addr = "127.0.0.1:3901"

[s3_api]
s3_region = "garage"
api_bind_addr = "[::]:3900"

[s3_web]
bind_addr = "[::]:3902"
root_domain = ".web.garage"
EOF
chmod 644 "$dir/garage.toml"

docker run -d --name "$NAME" -p 127.0.0.1::3900 -p 127.0.0.1::3902 \
    -e GARAGE_RPC_SECRET="$(hex 32)" \
    -v "$dir/garage.toml:/etc/garage.toml:ro" "$IMAGE" >/dev/null
g() { docker exec -e RUST_LOG=warn "$NAME" /garage "$@"; }
for _ in $(seq 100); do
    g status >/dev/null 2>&1 && break
    sleep 0.1
done
node=$(g node id -q 2>/dev/null | cut -d@ -f1)
g layout assign -z dc1 -c 1G "$node" >/dev/null
g layout apply --version 1 >/dev/null
key="GK$(hex 12)"
secret=$(hex 32)
g key import --yes -n notekpr "$key" "$secret" >/dev/null
g bucket create "$BUCKET" >/dev/null
g bucket allow --read --write --owner "$BUCKET" --key "$key" >/dev/null
g bucket website --allow "$BUCKET" >/dev/null
s3_port=$(docker port "$NAME" 3900/tcp | head -1 | sed 's/.*://')
web_port=$(docker port "$NAME" 3902/tcp | head -1 | sed 's/.*://')

# A signing key for the test.
mkdir -m 700 "$dir/gnupg"
gpg --homedir "$dir/gnupg" --batch --quiet --passphrase "" \
    --quick-generate-key "notekpr test" ed25519 sign never
gpg --homedir "$dir/gnupg" --batch --export >"$dir/public.gpg"

export FLATPAK_APP=$APP FLATPAK_BRANCH=stable
export FLATPAK_BUILD_REPO="$dir/build" FLATPAK_REPO_DIR="$dir/repo"
export FLATPAK_REPO_URL="http://localhost:$web_port" FLATPAK_BUCKET=$BUCKET
export FLATPAK_S3_ENDPOINT="http://127.0.0.1:$s3_port" FLATPAK_S3_REGION=garage
export FLATPAK_PUBLIC_KEY="$dir/public.gpg" FLATPAK_KEEP=1
export FLATPAK_ACCESS_KEY="$key" FLATPAK_SECRET_KEY="$secret"
FLATPAK_GPG_KEY=$(gpg --homedir "$dir/gnupg" --batch --armor --export-secret-keys)
export FLATPAK_GPG_KEY

# The stand-in app: one file saying its version, exported the way a build is.
build() {
    rm -rf "$dir/app"
    flatpak build-init "$dir/app" $APP org.gnome.Sdk org.gnome.Platform "$gnome" >/dev/null
    mkdir -p "$dir/app/files/bin"
    echo "$1" >"$dir/app/files/bin/version"
    # Something bigger that stays the same, for a delta to leave out.
    head -c 2000000 /dev/zero | tr '\0' 'n' >"$dir/app/files/bin/same"
    flatpak build-finish "$dir/app" --command=true >/dev/null
    flatpak build-export "$dir/build" "$dir/app" stable >/dev/null
}
publish() { scripts/release-flatpak-repo.sh; }
aws_() {
    AWS_ACCESS_KEY_ID=$key AWS_SECRET_ACCESS_KEY=$secret AWS_ENDPOINT_URL=$FLATPAK_S3_ENDPOINT \
        AWS_DEFAULT_REGION=garage AWS_CONFIG_FILE=/dev/null AWS_SHARED_CREDENTIALS_FILE=/dev/null aws "$@"
}
commit() { ostree --repo="$dir/repo" rev-parse "app/$APP/$(flatpak --default-arch)/stable"; }
# Flatpak as someone else's computer: an installation of the test's own.
fp() { FLATPAK_USER_DIR="$dir/flatpak" flatpak --user "$@"; }
installed() { cat "$dir/flatpak/app/$APP/current/active/files/bin/version"; }
fail() { echo "FAILED: $1" >&2; exit 1; }

echo "== the first version: published, added and installed"
build one
publish
first=$(commit)
fp remote-add notekpr "$FLATPAK_REPO_URL/notekpr.flatpakrepo"
fp install -y --noninteractive --no-deps --no-related notekpr $APP >/dev/null
[ "$(installed)" = one ] || fail "the first version isn't what got installed"

echo "== published again unchanged: nothing new"
publish
[ "$(commit)" = "$first" ] || fail "publishing the same build twice made a second version"

echo "== the second version, from a computer without the repository's copy: an update"
rm -rf "$dir/repo"
build two
publish
second=$(commit)
[ "$second" != "$first" ] || fail "the changed build made no new version"
ls "$dir/repo/deltas"/*/* >/dev/null 2>&1 || fail "no delta from the first version to the second"
fp update -y --noninteractive --no-deps --no-related $APP >/dev/null
[ "$(installed)" = two ] || fail "the update didn't bring the second version"

echo "== what the cache is told"
cache() { aws_ s3api head-object --bucket $BUCKET --key "$1" --query CacheControl --output text; }
object=$(aws_ s3api list-objects-v2 --bucket $BUCKET --prefix repo/objects/ --max-items 1 --query 'Contents[0].Key' --output text | head -1)
[[ "$(cache "$object")" == *immutable* ]] || fail "an object isn't cached for good: $(cache "$object")"
for file in repo/summary repo/summary.sig repo/config notekpr.flatpakrepo $APP.flatpakref index.html; do
    [ "$(cache "$file")" = "public, max-age=300" ] || fail "$file isn't cached for five minutes: $(cache "$file")"
done

echo "== the file that installs the app names the repository and Flathub"
ref=$(curl -sf "$FLATPAK_REPO_URL/$APP.flatpakref")
grep -q "^Url=$FLATPAK_REPO_URL/repo/$" <<<"$ref" || fail "the .flatpakref doesn't name the repository"
grep -q "^RuntimeRepo=https://dl.flathub.org/repo/flathub.flatpakrepo$" <<<"$ref" || fail "the .flatpakref doesn't name Flathub"

echo "== the address itself shows the front page, with the key's fingerprint"
page=$(curl -sf "$FLATPAK_REPO_URL/")
fpr=$(gpg --batch --show-keys --with-colons "$dir/public.gpg" | awk -F: '$1 == "fpr" { print $10; exit }')
grep -q "notekpr's Flatpak repository" <<<"$page" || fail "the address doesn't show the front page"
grep -q "${fpr:0:4} ${fpr:4:4} ${fpr:8:4}" <<<"$page" || fail "the front page doesn't show the signing key's fingerprint"
! grep -q "@FINGERPRINT@" <<<"$page" || fail "the front page's fingerprint wasn't filled in"

echo "== a third version: the first one is pruned from the bucket"
build three
publish
fp update -y --noninteractive --no-deps --no-related $APP >/dev/null
[ "$(installed)" = three ] || fail "the update didn't bring the third version"
gone="repo/objects/${first:0:2}/${first:2}.commit"
if aws_ s3api head-object --bucket $BUCKET --key "$gone" >/dev/null 2>&1; then
    fail "the first version is still in the bucket"
fi

echo "== a signing key other than the published one is refused"
mkdir -m 700 "$dir/other"
gpg --homedir "$dir/other" --batch --quiet --passphrase "" --quick-generate-key "someone else" ed25519 sign never
if FLATPAK_GPG_KEY=$(gpg --homedir "$dir/other" --batch --armor --export-secret-keys) publish 2>/dev/null; then
    fail "published with a key installs don't trust"
fi
gpgconf --homedir "$dir/other" --kill all >/dev/null 2>&1 || true

echo "The Flatpak repository publishes, installs and updates."
