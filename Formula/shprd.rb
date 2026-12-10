# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.5"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.5/shprd-0.1.5-aarch64-apple-darwin.tar.gz"
      sha256 "bfb0c12c01dfa365b6c8bbe72fe437993deb56e81acd799f37fa6568e07c503b"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.5/shprd-0.1.5-x86_64-apple-darwin.tar.gz"
      sha256 "cd8ba21beba208b24576ac033afddaa05db94b1245aa165659cc0b3d2638bccf"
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
