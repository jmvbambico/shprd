# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.9"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.9/shprd-0.1.9-aarch64-apple-darwin.tar.gz"
      sha256 "f527634859ddc502e98348c93f8f1a5050318794f415c10e3884698189a4fe42"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.9/shprd-0.1.9-x86_64-apple-darwin.tar.gz"
      sha256 "d6133d7bda172a28091d1859d0decf306dfb83e6904013dea2b2f49a937b7d04"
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
