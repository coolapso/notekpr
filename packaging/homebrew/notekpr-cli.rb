# The CLI on Homebrew: `brew install coolapso/tap/notekpr-cli`. Made for each
# release from packaging/homebrew in https://github.com/coolapso/notekpr:
# change it there, not here.
class NotekprCli < Formula
  desc "Command-line client for notekpr, end-to-end encrypted Markdown notes"
  homepage "https://notekpr.md"
  # macOS's, on Apple Silicon only (below); Linux has its own.
  url "https://github.com/coolapso/notekpr/releases/download/v@VERSION@/notekpr-cli_darwin_arm64.tar.gz"
  version "@VERSION@"
  sha256 "@SHA_CLI_DARWIN_ARM64@"
  license "AGPL-3.0-or-later"

  on_macos do
    depends_on arch: :arm64
    depends_on macos: :sonoma
  end

  on_linux do
    on_intel do
      url "https://github.com/coolapso/notekpr/releases/download/v@VERSION@/notekpr-cli_linux_amd64.tar.gz"
      sha256 "@SHA_CLI_LINUX_AMD64@"
    end
    on_arm do
      url "https://github.com/coolapso/notekpr/releases/download/v@VERSION@/notekpr-cli_linux_arm64.tar.gz"
      sha256 "@SHA_CLI_LINUX_ARM64@"
    end
  end

  def install
    bin.install "notekpr"
    bash_completion.install "completions/notekpr.bash" => "notekpr"
    zsh_completion.install "completions/_notekpr"
    fish_completion.install "completions/notekpr.fish"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/notekpr --version")
  end
end
