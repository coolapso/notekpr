#!/bin/sh
# Every login a release needs, checked before anything starts (task release,
# task release:publish): a sign-in that has expired stops the release here,
# saying what to do, instead of halfway through publishing it. Each check
# does what its step will, without asking anything: no terminal, no browser.
# Where a step takes a secret from the environment or, in CI, from Infisical,
# so does its check (AUR_KEY, COPR_CONFIG, GHCR_PASSWORD, REPO_*,
# FLATPAK_GPG_KEY, APT_GPG_KEY, HOMEBREW_TAP_TOKEN).
set -u
: "${CI_INFISICAL_PROJECT_ID:?the Infisical project, from the Taskfile}"
: "${NOTEKPR_INFISICAL_PROJECT_ID:?the Infisical project of notekpr itself, from the Taskfile}"
tmp=$(mktemp -d)
gnupg=
trap 'rm -rf "$tmp" ${gnupg:+"$gnupg"}' EXIT
# Ctrl+C too: where sh is dash, the keys in it would stay behind otherwise.
trap 'exit 130' INT TERM HUP
bad=
ok() { printf '✓ %s\n' "$1"; }
no() { printf '✗ %s\n' "$1" >&2; bad=1; }

# A secret from Infisical, as the release takes it, never asking: an expired
# sign-in would otherwise wait for one in a browser.
secret() { "$(dirname "$0")/ci-secret.sh" --no-ask "$1"; }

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

# The Flatpak and apt repositories (release:flatpak:repo, release:apt:repo):
# the buckets' key, tried by listing each bucket as publishing does, and each
# one's signing key, which must be the one whose public half is in the
# repository (installs trust that one). All from the environment or notekpr's
# own Infisical project (scripts/notekpr-secret.sh); a signing key is
# imported into a keyring in memory, or in the folder removed above where
# there is none.
own_secret() { "$(dirname "$0")/notekpr-secret.sh" --no-ask "$1"; }
access=${REPO_ACCESS_KEY:-}
[ -n "$access" ] || access=$(own_secret /cloudflare/R2_ACCESS_KEY_ID) || access=
secret_key=${REPO_SECRET_KEY:-}
[ -n "$secret_key" ] || secret_key=$(own_secret /cloudflare/R2_SECRET_ACCESS_KEY) || secret_key=
endpoint=${REPO_S3_ENDPOINT:-}
[ -n "$endpoint" ] || endpoint=$(own_secret /cloudflare/R2_ENDPOINT) || endpoint=
fingerprint() { awk -F: '$1 == "fpr" { print $10; exit }'; }
repository() {
  # $1: its name, $2: its bucket, $3: its signing key, if the environment
  # has it, $4: the key's place in Infisical, $5: the key's public half,
  # $6: the task that makes the key.
  if ! command -v aws >/dev/null; then
    no "$1: the AWS CLI is missing, which uploads it (Arch: sudo pacman -S aws-cli-v2)"
  elif [ -z "$access" ] || [ -z "$secret_key" ]; then
    no "$1: no key for its bucket: /cloudflare/R2_ACCESS_KEY_ID and /cloudflare/R2_SECRET_ACCESS_KEY in notekpr's Infisical project, prod (or REPO_ACCESS_KEY and REPO_SECRET_KEY in the environment)"
  elif [ -z "$endpoint" ]; then
    no "$1: no S3 endpoint for its bucket: /cloudflare/R2_ENDPOINT in notekpr's Infisical project, prod (or REPO_S3_ENDPOINT in the environment)"
  elif err=$(AWS_ACCESS_KEY_ID=$access AWS_SECRET_ACCESS_KEY=$secret_key \
    AWS_ENDPOINT_URL=$endpoint AWS_DEFAULT_REGION=${REPO_S3_REGION:?} \
    AWS_CONFIG_FILE=/dev/null AWS_SHARED_CREDENTIALS_FILE=/dev/null \
    aws s3api list-objects-v2 --bucket "$2" --max-keys 1 2>&1 >/dev/null); then
    ok "$1's bucket"
  else
    no "$1's bucket refused the key (/cloudflare/R2_ACCESS_KEY_ID, /cloudflare/R2_SECRET_ACCESS_KEY): $(printf '%s' "$err" | tail -1)"
  fi
  gpg_key=$3
  [ -n "$gpg_key" ] || gpg_key=$(own_secret "$4") || gpg_key=
  if [ ! -f "$5" ]; then
    no "$1: no signing key yet ($5): task $6 makes it, once"
  elif [ -z "$gpg_key" ]; then
    no "$1: no signing key: $4 in notekpr's Infisical project, prod"
  else
    gnupg=$(mktemp -d "${XDG_RUNTIME_DIR:-$tmp}/notekpr-logins.XXXXXX")
    printf '%s\n' "$gpg_key" | gpg --homedir "$gnupg" --batch --quiet --import 2>/dev/null
    have=$(gpg --homedir "$gnupg" --batch --list-secret-keys --with-colons 2>/dev/null | fingerprint)
    gpgconf --homedir "$gnupg" --kill all >/dev/null 2>&1
    rm -rf "$gnupg"
    if [ -n "$have" ] && [ "$have" = "$(gpg --batch --show-keys --with-colons "$5" 2>/dev/null | fingerprint)" ]; then
      ok "$1's signing key"
    else
      no "$1: the signing key ($4) isn't the one $5 is the public half of"
    fi
  fi
}
repository "The Flatpak repository" "${FLATPAK_BUCKET:?}" "${FLATPAK_GPG_KEY:-}" /flatpak/GPG_KEY "${FLATPAK_PUBLIC_KEY:?}" flatpak:key
repository "The apt repository" "${APT_BUCKET:?}" "${APT_GPG_KEY:-}" /apt/GPG_KEY "${APT_PUBLIC_KEY:?}" apt:key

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

# The Homebrew tap (release:homebrew): the token that pushes to it, asked of
# GitHub as a push asks; it goes to curl on stdin.
tap_token=${HOMEBREW_TAP_TOKEN:-}
[ -n "$tap_token" ] || tap_token=$(secret homebrew_tap) || tap_token=
if [ -z "$tap_token" ]; then
  no "The Homebrew tap: no token for it: the homebrew_tap secret in Infisical (or HOMEBREW_TAP_TOKEN in the environment)"
elif printf 'user = "x-access-token:%s"\n' "$tap_token" |
  curl -sf -K - -o /dev/null --max-time 30 \
    "https://github.com/coolapso/homebrew-tap.git/info/refs?service=git-receive-pack"; then
  ok "The Homebrew tap"
else
  no "The Homebrew tap refused the token, the homebrew_tap secret in Infisical (a GitHub token that may push to coolapso/homebrew-tap)"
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
