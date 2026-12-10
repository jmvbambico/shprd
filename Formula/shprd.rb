# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.6"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.6/shprd-0.1.6-aarch64-apple-darwin.tar.gz"
      sha256 "f76e93586dcf0dbb684105effd5189a73d983bb929a22daf468328a06abc7287"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.6/shprd-0.1.6-x86_64-apple-darwin.tar.gz"
      sha256 "67ee18a0d1e965b4bb3b679c727de3caeecd60f37888bad6f62aafbe8de8124f"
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
