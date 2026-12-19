# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.11"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.11/shprd-0.1.11-aarch64-apple-darwin.tar.gz"
      sha256 "c00cda5524f743f793a93135e5059477929da4efc96077d83aaa66f0eb14b964"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.11/shprd-0.1.11-x86_64-apple-darwin.tar.gz"
      sha256 "59ad4da4286c0eb404cdae4a847419eb12c795ca61b5afd8748b63b47ca1cabc"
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
