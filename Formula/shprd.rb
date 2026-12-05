# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.1"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.1/shprd-0.1.1-aarch64-apple-darwin.tar.gz"
      sha256 "3a30c40fb33f8b7d4c42a0df67d017b18d9c405fcdcb0bfe44b396565481794d"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.1/shprd-0.1.1-x86_64-apple-darwin.tar.gz"
      sha256 "33bee3473dc0cdc9673c216512b998bcf0ebe2eca5653bebf12a70a3954d12d9"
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
