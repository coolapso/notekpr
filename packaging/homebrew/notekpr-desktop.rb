# The desktop app on Homebrew: `brew install --cask
# coolapso/tap/notekpr-desktop`. Made for each release from
# packaging/homebrew in https://github.com/coolapso/notekpr: change it there,
# not here.
cask "notekpr-desktop" do
  version "@VERSION@"
  sha256 "@SHA_DESKTOP_DARWIN_ARM64@"

  url "https://github.com/coolapso/notekpr/releases/download/v#{version}/notekpr-desktop_darwin_arm64.dmg",
      verified: "github.com/coolapso/notekpr/"
  name "notekpr"
  desc "End-to-end encrypted, local-first Markdown notes"
  homepage "https://notekpr.md/"

  depends_on arch: :arm64
  depends_on macos: ">= :sonoma"

  app "notekpr.app"

  # Not signed with an Apple Developer ID yet: without this, macOS wouldn't
  # open the app until it's allowed in Privacy & Security.
  postflight do
    system_command "/usr/bin/xattr",
                   args: ["-dr", "com.apple.quarantine", "#{appdir}/notekpr.app"]
  end

  # Quit before it is replaced or removed. Settings, data and the Markdown
  # folder stay, as with every other way of removing the app.
  uninstall quit: "md.notekpr.Notekpr"
end
