#!/bin/sh
# Publish the release tagged at HEAD, once semrel has made it (`task
# release`; alone: `task release:publish`). Three parts run at once, as
# none needs another:
#   - here, one after the other: both images, then the CLI's and the desktop
#     app's files and packages (release:clients: GoReleaser, the AUR), then
#     the Flatpak repository (release:flatpak:repo, with the Flatpak
#     release:clients built), then the apt repository (release:apt:repo,
#     with the .deb files GoReleaser put on the release), then their COPR
#     builds (release:copr, from the source GoReleaser put there);
#   - the macOS files, built on a remote Mac, or GitHub's macOS
#     runner when it doesn't answer (release:macos:dispatch);
#   - the docs site (docs:deploy).
# Last, once the CLI's files and the macOS ones are on the release, the
# Homebrew formula and cask, made from both (release:homebrew).
# Each step is a task that can run again on its own. One that fails stops
# only what comes after it in its own part; at the end, what isn't out is
# listed as the tasks to run again once fixed.
set -u

tag=$(git describe --exact-match --tags --match 'v[0-9]*' HEAD) || {
  echo "HEAD has no release tag: task release publishes a release" >&2
  exit 1
}
version=${tag#v}

# Each line its task's name in front: three parts write at once.
step() { task --output prefixed "$@"; }

step release:macos:dispatch &
macos=$!
step docs:deploy &
docs=$!

todo=
for s in "docker:push VERSION=$version" "docker:push:demo VERSION=$version" release:clients release:flatpak:repo release:apt:repo release:copr; do
  if [ -z "$todo" ]; then
    # shellcheck disable=SC2086 # a task and its variables
    step $s && continue
  fi
  todo="$todo
  task $s"
done
wait "$macos" || todo="$todo
  task release:macos:dispatch"
wait "$docs" || todo="$todo
  task docs:deploy"

# Homebrew's needs the checksum lists of both parts.
case $todo in
  *release:clients* | *release:macos:dispatch*) todo="$todo
  task release:homebrew" ;;
  *) step release:homebrew || todo="$todo
  task release:homebrew" ;;
esac

if [ -n "$todo" ]; then
  printf '\nNot all of %s is out. Once fixed, run these on the tagged commit, in this order:%s\n' "$tag" "$todo" >&2
  exit 1
fi
echo "$tag is out: the images, the CLI and the desktop app everywhere, and the docs site."
