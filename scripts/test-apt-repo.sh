#!/usr/bin/env bash
# Publishing to the apt repository (scripts/release-apt-repo.sh), end to end,
# against a local Garage, an S3-compatible server, in Docker: small stand-in
# packages, for both architectures, are published, installed with apt in
# Debian and in Ubuntu 22.04 the way the docs say, published again as a newer
# version, and updated. Nothing of yours is touched: apt runs in containers,
# the signing key is made for the test, and everything is removed afterwards.
set -euo pipefail
cd "$(dirname "$0")/.."

IMAGE=dxflrs/garage:v2.1.0
# Where apt is tried: the newest Debian, and the oldest Ubuntu the desktop
# app is for.
SYSTEMS="debian:stable-slim ubuntu:22.04"
NAME="notekpr-test-apt-$$"
# Garage's web server answers for the bucket named as the host asked for.
BUCKET=localhost

hex() { od -An -tx1 -N"$1" /dev/urandom | tr -d ' \n'; }

dir=$(mktemp -d)
cleanup() {
    for system in $SYSTEMS; do
        docker rm -f "$NAME-${system%%:*}" >/dev/null 2>&1 || true
    done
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
# The repository as this computer reaches it, and as the containers do:
# they share Garage's network, so it is their localhost too.
here="http://localhost:$web_port"
there="http://localhost:3902"

# A signing key for the test, of the kind the repository's own is.
mkdir -m 700 "$dir/gnupg"
gpg --homedir "$dir/gnupg" --batch --quiet --passphrase "" \
    --quick-generate-key "notekpr test" rsa4096 sign never
gpg --homedir "$dir/gnupg" --batch --export >"$dir/public.gpg"

export APT_DEBS="$dir/debs" APT_REPO_DIR="$dir/repo"
export APT_REPO_URL="$there" APT_BUCKET=$BUCKET APT_PUBLIC_KEY="$dir/public.gpg" APT_KEEP=1
export REPO_S3_ENDPOINT="http://127.0.0.1:$s3_port" REPO_S3_REGION=garage
export REPO_ACCESS_KEY="$key" REPO_SECRET_KEY="$secret"
APT_GPG_KEY=$(gpg --homedir "$dir/gnupg" --batch --armor --export-secret-keys)
export APT_GPG_KEY

# The stand-in packages, named as the release's are (no version in the
# name): each holds one file saying its version. $2: something else that
# differs, for the same version built twice.
build() {
    rm -rf "$dir/debs"
    mkdir "$dir/debs"
    docker run --rm --user "$(id -u):$(id -g)" -v "$dir/debs:/out" debian:stable-slim sh -c '
        set -e
        for package in notekpr-cli notekpr-desktop; do
            for arch in amd64 arm64; do
                root=/tmp/$package-$arch
                mkdir -p $root/DEBIAN $root/usr/share/$package
                echo "$1" > $root/usr/share/$package/version
                echo "$2" > $root/usr/share/$package/build
                printf "Package: %s\nVersion: %s\nArchitecture: %s\nMaintainer: notekpr test <test@example.org>\nDescription: a stand-in for %s\n With a second line.\n" \
                    $package "$1" $arch $package > $root/DEBIAN/control
                dpkg-deb --root-owner-group --build $root /out/${package}_$arch.deb > /dev/null
            done
        done' sh "$1" "${2:-}"
}
publish() { APT_VERSION=$1 scripts/release-apt-repo.sh >/dev/null; }
aws_() {
    AWS_ACCESS_KEY_ID=$key AWS_SECRET_ACCESS_KEY=$secret AWS_ENDPOINT_URL=$REPO_S3_ENDPOINT \
        AWS_DEFAULT_REGION=garage AWS_CONFIG_FILE=/dev/null AWS_SHARED_CREDENTIALS_FILE=/dev/null aws "$@"
}
# apt as someone else's computer: a container of each system.
in_() { docker exec -e DEBIAN_FRONTEND=noninteractive -e DEBCONF_NOWARNINGS=yes "$NAME-${1%%:*}" sh -ec "$2"; }
installed() { in_ "$1" "cat /usr/share/$2/version"; }
fail() { echo "FAILED: $1" >&2; exit 1; }

echo "== the first version: published, added and installed"
build 1.0.0
publish 1.0.0
for system in $SYSTEMS; do
    docker run -d --name "$NAME-${system%%:*}" --network "container:$NAME" "$system" sleep infinity >/dev/null
    in_ "$system" "apt-get update -qq && apt-get install -y -qq --no-install-recommends wget ca-certificates > /dev/null"
    # What the docs and the front page say, at the test's address.
    in_ "$system" "
        install -d -m 0755 /etc/apt/keyrings
        wget -qO /etc/apt/keyrings/notekpr.gpg $there/notekpr.gpg
        wget -qO /etc/apt/sources.list.d/notekpr.sources $there/notekpr.sources
        apt-get update -qq
        apt-get install -y -qq notekpr-cli notekpr-desktop > /dev/null"
    for package in notekpr-cli notekpr-desktop; do
        [ "$(installed "$system" $package)" = 1.0.0 ] || fail "$system: $package 1.0.0 isn't what got installed"
    done
done
for arch in amd64 arm64; do
    index=$(curl -sf "$here/dists/stable/main/binary-$arch/Packages")
    for package in notekpr-cli notekpr-desktop; do
        grep -q "^Filename: pool/main/n/$package/${package}_1.0.0_$arch.deb$" <<<"$index" || fail "the repository has no $package for $arch"
    done
done

echo "== published again unchanged: nothing new"
signed=$(curl -sf "$here/dists/stable/InRelease")
publish 1.0.0
[ "$(curl -sf "$here/dists/stable/InRelease")" = "$signed" ] || fail "publishing the same packages twice signed the repository again"

echo "== the second version, from a computer without the repository's copy: an update"
rm -rf "$dir/repo"
build 1.0.1
publish 1.0.1
for system in $SYSTEMS; do
    in_ "$system" "apt-get update -qq && apt-get upgrade -y -qq > /dev/null"
    for package in notekpr-cli notekpr-desktop; do
        [ "$(installed "$system" $package)" = 1.0.1 ] || fail "$system: the update didn't bring $package 1.0.1"
    done
done

echo "== a published version built again: the published one stays"
index=$(curl -sf "$here/dists/stable/main/binary-amd64/Packages")
build 1.0.1 again
publish 1.0.1
[ "$(curl -sf "$here/dists/stable/main/binary-amd64/Packages")" = "$index" ] || fail "a package that was published already was replaced"

echo "== packages of another version than the release's are refused"
if publish 9.9.9 2>/dev/null; then
    fail "published packages that aren't the release's version"
fi

echo "== what the cache is told"
cache() { aws_ s3api head-object --bucket $BUCKET --key "$1" --query CacheControl --output text; }
by_hash=$(aws_ s3api list-objects-v2 --bucket $BUCKET --prefix dists/stable/main/binary-amd64/by-hash/ --max-items 1 --query 'Contents[0].Key' --output text | head -1)
for file in pool/main/n/notekpr-cli/notekpr-cli_1.0.1_amd64.deb "$by_hash"; do
    [[ "$(cache "$file")" == *immutable* ]] || fail "$file isn't cached for good: $(cache "$file")"
done
for file in dists/stable/InRelease dists/stable/Release dists/stable/Release.gpg \
    dists/stable/main/binary-amd64/Packages dists/stable/main/binary-arm64/Packages.gz \
    notekpr.gpg notekpr.sources index.html; do
    [ "$(cache "$file")" = "public, max-age=300" ] || fail "$file isn't cached for five minutes: $(cache "$file")"
done

echo "== the address itself shows the front page, with the key's fingerprint"
page=$(curl -sf "$here/")
fpr=$(gpg --batch --show-keys --with-colons "$dir/public.gpg" | awk -F: '$1 == "fpr" { print $10; exit }')
grep -q "notekpr's apt repository" <<<"$page" || fail "the address doesn't show the front page"
grep -q "${fpr:0:4} ${fpr:4:4} ${fpr:8:4}" <<<"$page" || fail "the front page doesn't show the signing key's fingerprint"
! grep -q "@FINGERPRINT@" <<<"$page" || fail "the front page's fingerprint wasn't filled in"

echo "== a third version: the first one is pruned from the bucket, the second stays"
build 1.0.2
publish 1.0.2
for system in $SYSTEMS; do
    in_ "$system" "apt-get update -qq && apt-get upgrade -y -qq > /dev/null"
    [ "$(installed "$system" notekpr-cli)" = 1.0.2 ] || fail "$system: the update didn't bring the third version"
done
if aws_ s3api head-object --bucket $BUCKET --key pool/main/n/notekpr-cli/notekpr-cli_1.0.0_amd64.deb >/dev/null 2>&1; then
    fail "the first version is still in the bucket"
fi
aws_ s3api head-object --bucket $BUCKET --key pool/main/n/notekpr-cli/notekpr-cli_1.0.1_amd64.deb >/dev/null 2>&1 ||
    fail "the second version left the bucket with the first"

echo "== a signing key other than the published one is refused"
mkdir -m 700 "$dir/other"
gpg --homedir "$dir/other" --batch --quiet --passphrase "" --quick-generate-key "someone else" ed25519 sign never
if APT_GPG_KEY=$(gpg --homedir "$dir/other" --batch --armor --export-secret-keys) publish 1.0.2 2>/dev/null; then
    fail "published with a key apt doesn't trust"
fi
gpgconf --homedir "$dir/other" --kill all >/dev/null 2>&1 || true

echo "The apt repository publishes, installs and updates."
