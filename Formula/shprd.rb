# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.20"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.20/shprd-0.1.20-aarch64-apple-darwin.tar.gz"
      sha256 "b40de0aa20592dbd8c4196f6e0234692482eeb0bac8e08b4aafdaa03f8ff8ec6"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.20/shprd-0.1.20-x86_64-apple-darwin.tar.gz"
      sha256 "3879e72b3f612c7ae97df4ea1461a3773c38293b9c242f5d91edf82a89671d4c"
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
