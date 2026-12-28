# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.2.1"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.2.1/shprd-0.2.1-aarch64-apple-darwin.tar.gz"
      sha256 "25743068fa18ec0a7fcf80d9b6cf05a35247910ca34a8d0d7015414a3f21d7b0"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.2.1/shprd-0.2.1-x86_64-apple-darwin.tar.gz"
      sha256 "171bd123ee0b42e853ae478ed0773d08bb54b2b5b0d4ea90bedc9e6a2a58a745"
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
