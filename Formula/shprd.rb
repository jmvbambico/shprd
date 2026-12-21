# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.12"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.12/shprd-0.1.12-aarch64-apple-darwin.tar.gz"
      sha256 "d103396fd9e7ec1b7b80dc8500cc85ad796de5d19c598e4178231f7b535fd82f"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.12/shprd-0.1.12-x86_64-apple-darwin.tar.gz"
      sha256 "6c3e1c7a1acc847c5c1d5ac3b7b74e16626ca7ae3f276a78bd2b5e4ba02b7566"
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
