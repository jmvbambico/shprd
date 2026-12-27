# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.19"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.19/shprd-0.1.19-aarch64-apple-darwin.tar.gz"
      sha256 "4063123921514656f6abb5116fc709b1ce3b83c33ebfcedb8a6e0cb3a78fac89"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.19/shprd-0.1.19-x86_64-apple-darwin.tar.gz"
      sha256 "c0aa100d2a940d0300925a3fe5b65b203a81b264f97fe391f5f31094da631851"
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
