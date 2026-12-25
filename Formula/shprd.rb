# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.18"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.18/shprd-0.1.18-aarch64-apple-darwin.tar.gz"
      sha256 "a54a50bd2e9eb7c0ab8a3f800970e07f3b2d60e897014e35a45d7be3c2a9a8d0"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.18/shprd-0.1.18-x86_64-apple-darwin.tar.gz"
      sha256 "278597a9b7fac56e3c395421ce32d9c3aa3f15f8389edaa78f24740286048d69"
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
