# Homebrew formula for shprd. The release workflow renders it with
# packaging/homebrew/render.sh and pushes it to the jmvbambico/homebrew-shprd tap.
# The values below are placeholders until rendered.
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "@VERSION@"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v@VERSION@/shprd-@VERSION@-aarch64-apple-darwin.tar.gz"
      sha256 "@SHA256_ARM64@"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v@VERSION@/shprd-@VERSION@-x86_64-apple-darwin.tar.gz"
      sha256 "@SHA256_X86_64@"
    end
  end

  def install
    bin.install "shprd"
    bin.install "shprd-tui"
  end

  test do
    assert_match "shprd #{version}", shell_output("#{bin}/shprd --version")
  end
end
