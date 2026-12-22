# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.15"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.15/shprd-0.1.15-aarch64-apple-darwin.tar.gz"
      sha256 "eab27aed72bd0437ecc3a4ab77bbc19746abe27f6fb4a12300fee01d1677a5db"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.15/shprd-0.1.15-x86_64-apple-darwin.tar.gz"
      sha256 "79750ef27c7cb3aaee51a96bda8c3a042594edaf397776ec05e7be5401cab084"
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
