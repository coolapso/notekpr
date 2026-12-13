#!/bin/sh
# A macOS build on a Mac of the maintainer's (Apple's tools run on Macs
# only). Not run here: scripts/macos-dispatch.sh sends it over SSH, where
# /bin/sh runs it from its input:
#
#   prepare          the clone below, made if missing and fetched from GitHub
#   release v1.2.3   task release:macos at that tag: the files on its GitHub Release
#   check <commit>   task ci:macos at that commit, pushed to the clone first (to
#                    refs/checks/latest): every Rust test, the files as a snapshot
#
# It builds in a clone of its own, ~/notekpr-builds/notekpr (never one you
# work in), and starts the build there detached, its output in
# ~/notekpr-builds/logs/<build>.log, which it follows: if the connection
# drops, the build goes on, and sent the same again while it does, this
# follows it instead of starting another. One build at a time. The Rust and
# the wasm-bindgen CLI the commit pins for release builds
# (packaging/Dockerfile, crates/web/Cargo.toml) are installed beside your
# own and used for the build only, as .github/workflows/macos.yml does on
# GitHub's runner.
#
# The Mac needs git, go-task and rustup on the PATH of commands run over
# SSH (~/.zshenv, which zsh reads for those; ~/.zshrc it doesn't), and for
# a release gh signed in to an account that may upload to it.
set -eu

home=$HOME/notekpr-builds
src=$home/notekpr
logs=$home/logs
# "<pid> <build>" of the build going on, if any.
lock=$home/building
host=$(hostname -s)

fail() {
  echo "$host: $*" >&2
  exit 1
}

# A command's output only if it fails.
quietly() {
  out=$("$@" 2>&1) || {
    printf '%s\n' "$out" >&2
    return 1
  }
}

# Whether $1 is a build this started and still going: the process may be
# gone, or its number someone else's by now (the build's shell names the
# logs).
building() {
  [ -n "$1" ] && ps -p "$1" -o args= 2> /dev/null | grep -qF "$logs/"
}

# Show the build's log until it ends ($3: from where), then end as it did.
follow() {
  tail -n "$3" -f "$logs/$2.log" &
  tailer=$!
  while kill -0 "$1" 2> /dev/null; do
    sleep 2
  done
  sleep 1
  kill "$tailer" 2> /dev/null || true
  wait "$tailer" 2> /dev/null || true
  code=$(cat "$logs/$2.status" 2> /dev/null || echo 1)
  if [ "$code" != 0 ]; then
    fail "$2 failed, its log: $logs/$2.log"
  fi
  echo "$host: $2 done"
  if [ "$mode" = check ]; then
    echo "$host: the files are in $src/dist/clients"
  fi
}

# Everything runs from here: sh reads this script from its input as it
# goes, and has read all of it once the last line runs. Nothing else may
# read that input.
main() {
  exec < /dev/null
  mode=${1:-}
  ref=${2:-}
  case $mode in
    prepare)
      if [ ! -d "$src/.git" ]; then
        echo "$host: cloning notekpr into $src"
        mkdir -p "$home"
        git clone --quiet https://github.com/coolapso/notekpr.git "$src"
      fi
      # The tags too: a snapshot is named after the last release.
      git -C "$src" fetch --quiet --force --tags origin
      return
      ;;
    release)
      case $ref in
        v[0-9]*) ;;
        *) fail "not a release tag: $ref" ;;
      esac
      case $ref in
        *[!0-9A-Za-z.+-]*) fail "not a release tag: $ref" ;;
      esac
      name=$ref
      job=release:macos
      ;;
    check)
      case $ref in
        *[!0-9a-f]* | '') fail "not a commit: $ref" ;;
      esac
      [ ${#ref} = 40 ] || fail "not a whole commit hash: $ref"
      name=check-$(printf '%.12s' "$ref")
      job=ci:macos
      ;;
    *) fail "usage: macos-build.sh prepare | release <tag> | check <commit>" ;;
  esac

  missing=
  for tool in git task rustup cargo; do
    command -v "$tool" > /dev/null 2>&1 || missing="$missing $tool"
  done
  if [ "$mode" = release ]; then
    command -v gh > /dev/null 2>&1 || missing="$missing gh"
  fi
  if [ -n "$missing" ]; then
    fail "not on the PATH of commands run over SSH:$missing (set it in ~/.zshenv)"
  fi
  if [ "$mode" = release ] && ! gh auth status > /dev/null 2>&1; then
    fail "gh isn't signed in (gh auth login), or can't read its sign-in over SSH"
  fi

  mkdir -p "$logs"
  if [ -f "$lock" ]; then
    pid=
    other=
    read -r pid other < "$lock" || true
    if building "$pid"; then
      if [ "$other" = "$name" ]; then
        echo "$host: $name is still being built: following it ($logs/$name.log)"
        follow "$pid" "$name" 40
        return
      fi
      fail "busy building $other: run this again once it's done ($logs/$other.log)"
    fi
    rm -f "$lock"
  fi

  [ -d "$src/.git" ] || fail "no clone in $src yet: prepare comes first"
  cd "$src"
  if [ "$mode" = release ]; then
    git fetch --quiet --force --tags origin
  fi
  git cat-file -e "$ref^{commit}" 2> /dev/null ||
    fail "$ref isn't here: a release's tag comes from GitHub, a check's commit is pushed first"
  git checkout --quiet --force --detach "$ref"

  rust=$(sed -nE 's/^FROM rust:([0-9.]+)-.*/\1/p' packaging/Dockerfile)
  bindgen=$(sed -nE 's/^wasm-bindgen = "=([0-9.]+)".*/\1/p' crates/web/Cargo.toml)
  if [ -z "$rust" ] || [ -z "$bindgen" ]; then
    fail "can't tell which Rust and wasm-bindgen $ref builds with"
  fi
  echo "$host: Rust $rust and wasm-bindgen $bindgen"
  quietly rustup toolchain install "$rust" --profile minimal
  quietly rustup target add --toolchain "$rust" aarch64-apple-darwin wasm32-unknown-unknown
  tools=$home/tools/wasm-bindgen-$bindgen
  if [ ! -x "$tools/bin/wasm-bindgen" ]; then
    echo "$host: installing the wasm-bindgen CLI $bindgen (once)"
    quietly cargo "+$rust" install wasm-bindgen-cli --version "$bindgen" --locked --root "$tools"
  fi
  export RUSTUP_TOOLCHAIN="$rust" PATH="$tools/bin:$PATH"

  rm -f "$logs/$name.status"
  : > "$logs/$name.log"
  # shellcheck disable=SC2016 # the inner shell's own arguments
  nohup /bin/sh -c 'task "$1" >> "$2" 2>&1; echo $? > "$3"' \
    build "$job" "$logs/$name.log" "$logs/$name.status" > /dev/null 2>&1 &
  pid=$!
  echo "$pid $name" > "$lock"
  echo "$host: building $name (task $job), its log: $logs/$name.log"
  follow "$pid" "$name" +1
}

main "$@"
