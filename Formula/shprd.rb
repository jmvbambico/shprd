# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.8"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.8/shprd-0.1.8-aarch64-apple-darwin.tar.gz"
      sha256 "634b793ccb2ed7940f984ce44892f8bc8de3d8eb74ba6543b579b957c8886a33"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.8/shprd-0.1.8-x86_64-apple-darwin.tar.gz"
      sha256 "87078f703afb96448b989c643aecadf74603cfb3ddacbb9282041d1c7e2b5e6e"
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
