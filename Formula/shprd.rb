# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.10"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.10/shprd-0.1.10-aarch64-apple-darwin.tar.gz"
      sha256 "8766c3bd95c24a18e4841ed91631b7e22ba35dd4726134342d676acd90f56151"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.10/shprd-0.1.10-x86_64-apple-darwin.tar.gz"
      sha256 "9826ce5d57db60588f9ba6a4ba8892dacc5e4c70e9abb068a23042263d3556c3"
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
