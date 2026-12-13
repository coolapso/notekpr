#!/bin/sh
# Have a Mac make the macOS files, and wait for it:
#
#   scripts/macos-dispatch.sh release   for the release tagged at HEAD (task release:macos:dispatch)
#   scripts/macos-dispatch.sh check     for what's here now, publishing nothing (task ci:macos:dispatch)
#
# On the Mac MAC_HOST names (an SSH destination; the Taskfile's default is
# the maintainer's, mac01) when it answers over SSH: scripts/macos-build.sh
# builds there. A release's tag comes from GitHub; a check's code goes over
# SSH, with `git push`, so unpushed commits and uncommitted changes can be
# checked too and nothing reaches GitHub. Otherwise on GitHub's macOS
# runner (.github/workflows/macos.yml), or there at once with
# MAC_HOST=github, which can check only what's on GitHub. Either way the
# build runs on without this: Ctrl+C stops only the following, and a build
# still going is followed when this runs again, not started twice.
set -eu
cd "$(dirname "$0")/.."

repo=coolapso/notekpr
mode=${1:-}
host=${MAC_HOST:-github}

case $mode in
  release)
    ref=$(git describe --exact-match --tags --match 'v[0-9]*' HEAD 2> /dev/null) || {
      echo "HEAD has no release tag: the macOS files are made for a release (task release)" >&2
      exit 1
    }
    ;;
  check)
    # What's here, uncommitted changes and new files included (not what
    # .gitignore leaves out), as a commit of its own, made with an index of
    # its own: this checkout, its index and its history stay as they are.
    # The same files make the same commit, so a check still going for them
    # is followed.
    head=$(git rev-parse HEAD)
    index=$(mktemp)
    trap 'rm -f "$index"' EXIT
    cp "$(git rev-parse --git-path index)" "$index"
    GIT_INDEX_FILE=$index git add --all
    tree=$(GIT_INDEX_FILE=$index git write-tree)
    if [ "$tree" = "$(git rev-parse 'HEAD^{tree}')" ]; then
      ref=$head
      what="HEAD ($(git rev-parse --short HEAD))"
    else
      date=$(git show -s --format=%cI HEAD)
      ref=$(GIT_AUTHOR_NAME=macos-dispatch GIT_AUTHOR_EMAIL=macos-dispatch@localhost \
        GIT_COMMITTER_NAME=macos-dispatch GIT_COMMITTER_EMAIL=macos-dispatch@localhost \
        GIT_AUTHOR_DATE=$date GIT_COMMITTER_DATE=$date \
        git commit-tree "$tree" -p HEAD -m "macOS check: uncommitted changes")
      what="HEAD ($(git rev-parse --short HEAD)) with its uncommitted changes"
    fi
    ;;
  *)
    echo "usage: $0 release|check" >&2
    exit 2
    ;;
esac

if [ "$host" != github ]; then
  if ssh -o BatchMode=yes -o ConnectTimeout=5 "$host" true 2> /dev/null; then
    echo "The macOS build: on $host"
    if [ "$mode" = check ]; then
      echo "Checking $what"
      ssh -o BatchMode=yes "$host" /bin/sh -s -- prepare < scripts/macos-build.sh
      GIT_SSH_COMMAND="ssh -o BatchMode=yes" \
        git push --quiet --force "$host:notekpr-builds/notekpr" "$ref:refs/checks/latest"
    fi
    code=0
    ssh -o BatchMode=yes -o ServerAliveInterval=30 "$host" /bin/sh -s -- "$mode" "$ref" \
      < scripts/macos-build.sh || code=$?
    case $code in
      0) ;;
      255) echo "Lost the connection to $host, where the build goes on: run this again to follow it." >&2 ;;
      *) echo "The macOS build failed on $host. Once fixed, run this again (MAC_HOST=github: on GitHub's macOS runner instead)." >&2 ;;
    esac
    exit "$code"
  fi
  echo "$host doesn't answer over SSH (ssh $host to see why): the macOS build goes to GitHub's macOS runner"
fi

if [ -z "${GH_TOKEN:-}${GITHUB_TOKEN:-}" ] && ! gh auth status > /dev/null 2>&1; then
  echo "Set GITHUB_TOKEN, or sign in with gh auth login." >&2
  exit 1
fi

# The runs are told apart by their names (the workflow's run-name), which
# end in the tag, or in the branch for a check.
if [ "$mode" = release ]; then
  on=$ref
  # A run for this tag still going (following it stopped): follow that one.
  id=$(gh run list --repo "$repo" --workflow macos.yml --event workflow_dispatch \
    --json databaseId,displayTitle,status \
    --jq "map(select((.displayTitle | endswith(\" $on\")) and .status != \"completed\"))[0].databaseId // empty")
else
  # GitHub's runner checks a branch as it is on GitHub.
  if [ "$ref" != "$head" ]; then
    echo "GitHub's runner checks only what's on GitHub, and there are uncommitted changes: commit and push them, or check them on the Mac" >&2
    exit 1
  fi
  on=$(git symbolic-ref --quiet --short HEAD) || {
    echo "Not on a branch, which GitHub's runner checks: check out the branch HEAD is on" >&2
    exit 1
  }
  if [ "$(git rev-parse --verify --quiet "origin/$on" || true)" != "$head" ]; then
    echo "$on on GitHub isn't HEAD, and GitHub's runner checks it as it is there: push it first" >&2
    exit 1
  fi
  id=
fi
if [ -z "$id" ]; then
  since=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  if [ "$mode" = release ]; then
    gh workflow run macos.yml --repo "$repo" --ref "$on" -f tag="$on"
  else
    gh workflow run macos.yml --repo "$repo" --ref "$on"
  fi
  # The run just asked for: the workflow's newest for it since.
  for _ in $(seq 30); do
    id=$(gh run list --repo "$repo" --workflow macos.yml --event workflow_dispatch --created ">=$since" \
      --json databaseId,displayTitle --jq "map(select(.displayTitle | endswith(\" $on\")))[0].databaseId // empty")
    [ -n "$id" ] && break
    sleep 2
  done
  if [ -z "$id" ]; then
    echo "The macOS build didn't start: gh run list --repo $repo --workflow macos.yml" >&2
    exit 1
  fi
fi
echo "The macOS build: https://github.com/$repo/actions/runs/$id"
gh run watch "$id" --repo "$repo" --exit-status > /dev/null
