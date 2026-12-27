# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.2.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.2.0/shprd-0.2.0-aarch64-apple-darwin.tar.gz"
      sha256 "d87e6862153e8b77473ad6710b061edeeb4690fa8e2d07be65b7bd19c970e21b"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.2.0/shprd-0.2.0-x86_64-apple-darwin.tar.gz"
      sha256 "49984c4cd8ef78e4b8bf5828c18bbd248e6f4fd86b2f9adb757a576c878f637f"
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
