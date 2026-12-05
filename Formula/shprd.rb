# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.2"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.2/shprd-0.1.2-aarch64-apple-darwin.tar.gz"
      sha256 "91b392457c4bb2d623becac9125aa560c50adae84fe7a833171240724108b5d1"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.2/shprd-0.1.2-x86_64-apple-darwin.tar.gz"
      sha256 "cce4158dceb4092badc58fd3b5ed554ab482950f26f267fdfa7dbbf90e2ecf0a"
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
