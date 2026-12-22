# frozen_string_literal: true

# Homebrew formula for shprd. Do not edit by hand: each release renders it with scripts/homebrew/render.sh
# (from scripts/homebrew/shprd.rb.in) and opens a pull request.
# Install: brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
#          brew trust jmvbambico/shprd
#          brew install shprd
class Shprd < Formula
  desc "Orchestrates coding agents inside terminal multiplexers"
  homepage "https://github.com/jmvbambico/shprd"
  version "0.1.16"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.16/shprd-0.1.16-aarch64-apple-darwin.tar.gz"
      sha256 "2112a1f31e3aef826f1327dbee49acc96f55d1c2975cec2e83a29690fe9a74f3"
    end
    on_intel do
      url "https://github.com/jmvbambico/shprd/releases/download/v0.1.16/shprd-0.1.16-x86_64-apple-darwin.tar.gz"
      sha256 "bcc80a885049299386058106f24a918482c78800f1e8ad10e72400ef79a357c6"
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
