# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.14"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.14/shprd-0.1.14-aarch64-apple-darwin.tar.gz"
      sha256 "e20bb490437a51b253a395f94cf1411c278d89545aa14e8e83434f5c097eabfb"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.14/shprd-0.1.14-x86_64-apple-darwin.tar.gz"
      sha256 "311c2a09f07b0eb518517d6d4267fe66429c57de0e1c23043bbadf5616b64a1e"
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
