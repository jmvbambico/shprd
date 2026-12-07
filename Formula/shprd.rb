# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.3"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.3/shprd-0.1.3-aarch64-apple-darwin.tar.gz"
      sha256 "f4cbe59a6a277a42479a0058f0a921cb628d756cb34d7f8634ada27da8118182"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.3/shprd-0.1.3-x86_64-apple-darwin.tar.gz"
      sha256 "a7b8784d9991aec714f0b6ae914bb09996ca9f4a72bd26a3fe5cb9bb7a2f8ee4"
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
