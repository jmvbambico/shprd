# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.4"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.4/shprd-0.1.4-aarch64-apple-darwin.tar.gz"
      sha256 "178fa032d1321420e89dab22a449cda9783393ec702a96cb734a7eb2d32ef87b"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.4/shprd-0.1.4-x86_64-apple-darwin.tar.gz"
      sha256 "bbe4804707502ad78b5960ed29cea211668f6ad58f53fc880d06e95fa1b35714"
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
